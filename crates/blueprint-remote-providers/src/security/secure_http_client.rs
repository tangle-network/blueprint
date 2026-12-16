//! Provider HTTP with origin-bound credentials, bounded bodies and no redirects.

use crate::managed::ProviderErrorCode;
use crate::{Error, Result};
use reqwest::{Client, Method, Response, header};
use std::time::Duration;
use url::{Host, Url};

/// Waits before each resend of a request the provider answered 429. Vast enforces a minimum interval per endpoint
/// and key and sends no `Retry-After` (docs.vast.ai/api-reference/rate-limits-and-errors); a lease reads the same
/// instance twice in a row (status, then completion), so an unretried 429 failed it. A 429 is a refusal before any
/// work, so a resend cannot act twice. 5 s in all, inside the caller's 10 s read bound.
const RATE_LIMIT_BACKOFF: [Duration; 3] = [
    Duration::from_millis(500),
    Duration::from_millis(1500),
    Duration::from_millis(3000),
];
/// The longest `Retry-After` honored before resending; a longer one answers `RateLimited` at once.
const RATE_LIMIT_RETRY_AFTER_MAX: Duration = Duration::from_secs(5);

pub struct SecureHttpClient {
    client: Client,
    origin: Option<String>,
}

impl SecureHttpClient {
    pub fn new() -> Result<Self> {
        Self::build(None)
    }

    pub fn with_endpoint(endpoint: &str) -> Result<Self> {
        let url = Url::parse(endpoint)
            .map_err(|_| Error::ConfigurationError("Invalid provider endpoint".into()))?;
        let loopback = match url.host() {
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            Some(Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
            None => false,
        };
        if !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || !(url.scheme() == "https" || (url.scheme() == "http" && loopback))
        {
            return Err(Error::ConfigurationError(
                "Provider endpoint requires HTTPS or loopback HTTP".into(),
            ));
        }
        Self::build(Some(url.origin().ascii_serialization()))
    }

    fn build(origin: Option<String>) -> Result<Self> {
        let client = Client::builder()
            .https_only(origin.is_none())
            .use_rustls_tls()
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!(
                "blueprint-remote-providers/",
                env!("CARGO_PKG_VERSION")
            ))
            .build()
            .map_err(|_| Error::HttpError("Provider client initialization failed".into()))?;
        Ok(Self { client, origin })
    }

    fn url(&self, value: &str) -> Result<Url> {
        let url = Url::parse(value)
            .map_err(|_| Error::ConfigurationError("Invalid provider request URL".into()))?;
        if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
            return Err(Error::ConfigurationError(
                "Invalid provider request URL".into(),
            ));
        }
        let allowed = match &self.origin {
            Some(origin) => url.origin().ascii_serialization() == *origin,
            None => {
                url.scheme() == "https"
                    && url.host_str().is_some_and(|host| {
                        [
                            "ec2.amazonaws.com",
                            "s3.amazonaws.com",
                            "sts.amazonaws.com",
                            "iam.amazonaws.com",
                            "compute.googleapis.com",
                            "storage.googleapis.com",
                            "iam.googleapis.com",
                            "management.azure.com",
                            "storage.azure.com",
                            "api.digitalocean.com",
                            "api.vultr.com",
                            "cloud.lambdalabs.com",
                            "cloud.lambda.com",
                            "api.runpod.io",
                            "rest.runpod.io",
                            "console.vast.ai",
                            "api.coreweave.com",
                            "api.paperspace.io",
                            "api.fluidstack.io",
                            "marketplace.tensordock.com",
                            "dashboard.tensordock.com",
                            "api.akash.network",
                            "api.io.net",
                            "api.primeintellect.ai",
                            "api.render.com",
                            "api.lium.ai",
                            "lium.io",
                            "api.hetzner.cloud",
                            "api.crusoecloud.com",
                            "api.rendernetwork.com",
                            "api.ovh.com",
                            "api.us.ovhcloud.com",
                            "kubernetes.default.svc",
                            "kubernetes.default.svc.cluster.local",
                        ]
                        .iter()
                        .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
                    })
            }
        };
        if !allowed {
            return Err(Error::ConfigurationError(
                "Request outside provider API origin".into(),
            ));
        }
        Ok(url)
    }

    fn authenticated(
        &self,
        method: Method,
        url: &str,
        auth: &ApiAuthentication,
        body: Option<&serde_json::Value>,
    ) -> Result<reqwest::RequestBuilder> {
        let url = self.url(url)?;
        let mut request = self.client.request(method.clone(), url.clone());
        if let Some(body) = body {
            request = request.json(body);
        }
        Ok(match auth {
            ApiAuthentication::Bearer { token } => request.bearer_auth(token),
            ApiAuthentication::ApiKey { key, header_name } => {
                let mut value = header::HeaderValue::from_str(key)
                    .map_err(|_| Error::Provider(ProviderErrorCode::InvalidRequest))?;
                value.set_sensitive(true);
                request.header(header_name, value)
            }
            ApiAuthentication::Ovh {
                application_key,
                application_secret,
                consumer_key,
                timestamp,
            } => {
                use sha1::{Digest, Sha1};
                // OVH signs the exact URL and body sent; `json()` serializes the same way.
                let body = body.map(ToString::to_string).unwrap_or_default();
                let timestamp = timestamp.to_string();
                let signed = [
                    application_secret.as_str(),
                    consumer_key,
                    method.as_str(),
                    url.as_str(),
                    &body,
                    &timestamp,
                ]
                .join("+");
                request
                    .header("X-Ovh-Application", application_key.as_str())
                    .header("X-Ovh-Consumer", consumer_key.as_str())
                    .header("X-Ovh-Timestamp", timestamp)
                    .header(
                        "X-Ovh-Signature",
                        format!("$1${}", hex::encode(Sha1::digest(signed))),
                    )
            }
            ApiAuthentication::Crusoe { key_id, secret } => {
                // Crusoe signs the path, sorted query, verb and timestamp with the decoded secret.
                use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
                let invalid = || Error::Provider(ProviderErrorCode::InvalidRequest);
                let secret = URL_SAFE_NO_PAD
                    .decode(secret.trim_end_matches('='))
                    .map_err(|_| invalid())?;
                let mut pairs: Vec<_> = url.query_pairs().into_owned().collect();
                pairs.sort_by(|a, b| a.0.cmp(&b.0));
                let query = url::form_urlencoded::Serializer::new(String::new())
                    .extend_pairs(pairs)
                    .finish();
                let timestamp = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
                let message = format!("{}\n{query}\n{method}\n{timestamp}\n", url.path());
                let key = aws_lc_rs::hmac::Key::new(aws_lc_rs::hmac::HMAC_SHA256, &secret);
                let signature = aws_lc_rs::hmac::sign(&key, message.as_bytes());
                let mut value = header::HeaderValue::from_str(&format!(
                    "Bearer 1.0:{key_id}:{}",
                    URL_SAFE_NO_PAD.encode(signature.as_ref())
                ))
                .map_err(|_| invalid())?;
                value.set_sensitive(true);
                request
                    .header("X-Crusoe-Timestamp", timestamp)
                    .header(header::AUTHORIZATION, value)
            }
            ApiAuthentication::None => request,
        })
    }

    async fn send(&self, mut request: reqwest::RequestBuilder) -> Result<Response> {
        const MAX_BODY: usize = 10 * 1024 * 1024;
        let mut waits = RATE_LIMIT_BACKOFF.iter();
        let mut response = loop {
            let resend = request.try_clone();
            let response = request
                .send()
                .await
                .map_err(|_| Error::Provider(ProviderErrorCode::Indeterminate))?;
            if response.status() != reqwest::StatusCode::TOO_MANY_REQUESTS {
                break response;
            }
            let retry_after = response
                .headers()
                .get(header::RETRY_AFTER)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse::<u64>().ok())
                .map(Duration::from_secs);
            match (resend, waits.next()) {
                (Some(resend), Some(wait))
                    if retry_after.is_none_or(|after| after <= RATE_LIMIT_RETRY_AFTER_MAX) =>
                {
                    tokio::time::sleep(retry_after.unwrap_or(*wait)).await;
                    request = resend;
                }
                _ => break response,
            }
        };
        let status = response.status();
        if !status.is_success() && status != reqwest::StatusCode::NOT_FOUND {
            return Err(match status.as_u16() {
                401 | 403 => Error::Provider(ProviderErrorCode::AuthRejected),
                402 => Error::Provider(ProviderErrorCode::Quota),
                429 => Error::Provider(ProviderErrorCode::RateLimited),
                500..=599 => Error::Provider(ProviderErrorCode::Indeterminate),
                code => match refusal_reason(&mut response).await {
                    Some(reason) => Error::HttpError(format!("HTTP {code}: {reason}")),
                    None => Error::Provider(ProviderErrorCode::ProviderError),
                },
            });
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_BODY as u64)
        {
            return Err(Error::Provider(ProviderErrorCode::ProviderError));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| Error::Provider(ProviderErrorCode::Indeterminate))?
        {
            if chunk.len() > MAX_BODY - body.len() {
                return Err(Error::Provider(ProviderErrorCode::ProviderError));
            }
            body.extend_from_slice(&chunk);
        }
        // Preserve status and headers for native parsing; error bodies never escape.
        if status == reqwest::StatusCode::NOT_FOUND {
            body.clear();
        }
        let mut bounded = http::Response::builder().status(status);
        *bounded.headers_mut().expect("valid HTTP response builder") = response.headers().clone();
        bounded
            .body(body)
            .map(Response::from)
            .map_err(|_| Error::Provider(ProviderErrorCode::ProviderError))
    }

    pub async fn authenticated_request(
        &self,
        method: Method,
        url: &str,
        auth: &ApiAuthentication,
        body: Option<serde_json::Value>,
    ) -> Result<Response> {
        self.send(self.authenticated(method, url, auth, body.as_ref())?)
            .await
    }

    pub async fn get(&self, url: &str, auth: &ApiAuthentication) -> Result<Response> {
        self.authenticated_request(Method::GET, url, auth, None)
            .await
    }

    pub async fn post(
        &self,
        url: &str,
        auth: &ApiAuthentication,
        body: Option<serde_json::Value>,
    ) -> Result<Response> {
        self.authenticated_request(Method::POST, url, auth, body)
            .await
    }

    pub async fn post_json(
        &self,
        url: &str,
        auth: &ApiAuthentication,
        body: serde_json::Value,
    ) -> Result<Response> {
        self.post(url, auth, Some(body)).await
    }

    pub async fn post_json_idempotent(
        &self,
        url: &str,
        auth: &ApiAuthentication,
        body: serde_json::Value,
        key: &str,
    ) -> Result<Response> {
        if key.len() != 64 || !key.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(Error::Provider(ProviderErrorCode::InvalidRequest));
        }
        self.send(
            self.authenticated(Method::POST, url, auth, Some(&body))?
                .header("Idempotency-Key", key),
        )
        .await
    }

    pub async fn post_form(
        &self,
        url: &str,
        auth: &ApiAuthentication,
        form: &std::collections::HashMap<String, String>,
    ) -> Result<Response> {
        let request = self.authenticated(Method::POST, url, auth, None)?;
        self.send(request.form(form)).await
    }

    pub async fn delete(&self, url: &str, auth: &ApiAuthentication) -> Result<Response> {
        self.authenticated_request(Method::DELETE, url, auth, None)
            .await
    }
}

/// The reason a provider gave for refusing a request: the string `error` code and the first string `msg`, `message`
/// or `detail` of a small JSON body, printable ASCII only and at most 300 characters. A bare 400 hid why GPU rentals
/// failed (16 Dec 2026). Any other body yields nothing.
async fn refusal_reason(response: &mut Response) -> Option<String> {
    const LIMIT: usize = 16 * 1024;
    let mut body = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        if chunk.len() > LIMIT - body.len() {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    let document: serde_json::Value = serde_json::from_slice(&body).ok()?;
    let text = ["msg", "message", "detail"]
        .iter()
        .find_map(|field| document[*field].as_str());
    let reason = match (document["error"].as_str(), text) {
        (Some(code), Some(text)) => format!("{code}: {text}"),
        (code, text) => code.or(text)?.to_owned(),
    };
    let reason: String = reason
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(300)
        .collect();
    (!reason.is_empty()).then_some(reason)
}

/// API authentication methods
#[derive(Clone, zeroize::Zeroize, zeroize::ZeroizeOnDrop)]
pub enum ApiAuthentication {
    /// Bearer token authentication
    Bearer { token: String },
    /// API key in custom header
    ApiKey { key: String, header_name: String },
    /// OVH's signed headers; `timestamp` is OVH's clock, from `/auth/time`.
    Ovh {
        application_key: String,
        application_secret: String,
        consumer_key: String,
        timestamp: i64,
    },
    /// Crusoe's HMAC-signed bearer; `secret` is the url-safe base64 key from the console.
    Crusoe { key_id: String, secret: String },
    /// No authentication
    None,
}

impl std::fmt::Debug for ApiAuthentication {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bearer { .. } => f
                .debug_struct("Bearer")
                .field("token", &"[REDACTED]")
                .finish(),
            Self::ApiKey { header_name, .. } => f
                .debug_struct("ApiKey")
                .field("key", &"[REDACTED]")
                .field("header_name", header_name)
                .finish(),
            Self::Ovh { .. } => f.debug_struct("Ovh").finish_non_exhaustive(),
            Self::Crusoe { .. } => f.debug_struct("Crusoe").finish_non_exhaustive(),
            Self::None => write!(f, "None"),
        }
    }
}

impl ApiAuthentication {
    pub fn digitalocean(token: String) -> Self {
        Self::Bearer { token }
    }

    pub fn google_cloud(token: String) -> Self {
        Self::Bearer { token }
    }

    pub fn azure(token: String) -> Self {
        Self::Bearer { token }
    }

    pub fn vultr(api_key: String) -> Self {
        Self::Bearer { token: api_key }
    }

    pub fn lambda_labs(api_key: String) -> Self {
        Self::Bearer { token: api_key }
    }

    pub fn runpod(api_key: String) -> Self {
        Self::Bearer { token: api_key }
    }

    pub fn vast_ai(api_key: String) -> Self {
        Self::Bearer { token: api_key }
    }

    pub fn coreweave(token: String) -> Self {
        Self::Bearer { token }
    }

    pub fn paperspace(api_key: String) -> Self {
        Self::ApiKey {
            key: api_key,
            header_name: "x-api-key".to_string(),
        }
    }

    pub fn fluidstack(api_key: String) -> Self {
        Self::ApiKey {
            key: api_key,
            header_name: "api-key".to_string(),
        }
    }

    pub fn tensordock(api_key: String, api_token: String) -> Self {
        Self::ApiKey {
            key: format!("{api_key}:{api_token}"),
            header_name: "Authorization".to_string(),
        }
    }

    pub fn akash(token: String) -> Self {
        Self::Bearer { token }
    }

    pub fn io_net(api_key: String) -> Self {
        Self::Bearer { token: api_key }
    }

    pub fn prime_intellect(api_key: String) -> Self {
        Self::Bearer { token: api_key }
    }

    pub fn render(api_key: String) -> Self {
        Self::Bearer { token: api_key }
    }

    pub fn bittensor_lium(api_key: String) -> Self {
        Self::ApiKey {
            key: api_key,
            header_name: "X-API-Key".into(),
        }
    }

    pub fn hetzner(api_token: String) -> Self {
        Self::Bearer { token: api_token }
    }

    pub fn crusoe(key_id: String, secret: String) -> Self {
        Self::Crusoe { key_id, secret }
    }
}

impl Default for SecureHttpClient {
    fn default() -> Self {
        Self::new().expect("Failed to create secure HTTP client")
    }
}
