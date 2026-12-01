use crate::{CloudProvider, InstanceStatus, ProvisionedInstance};
use serde::{Deserialize, Serialize};

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderErrorCode {
    InvalidRequest,
    AuthRejected,
    ProviderNotConfigured,
    NoStock,
    SkuUnknown,
    Unsupported,
    StillPresent,
    Preempted,
    Quota,
    RateLimited,
    NotFound,
    Conflict,
    Indeterminate,
    ProviderError,
}

/// The one SDK error classification; caller configuration and encoding are invalid requests.
impl From<crate::Error> for ProviderErrorCode {
    fn from(error: crate::Error) -> Self {
        use crate::Error as E;
        match error {
            E::Provider(code) => code,
            E::ProviderNotConfigured(_) => Self::ProviderNotConfigured,
            E::ConfigurationError(_) | E::SerializationError(_) => Self::InvalidRequest,
            _ => Self::ProviderError,
        }
    }
}

impl core::fmt::Display for ProviderErrorCode {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let value = serde_json::to_value(self).map_err(|_| core::fmt::Error)?;
        f.write_str(value.as_str().ok_or(core::fmt::Error)?)
    }
}

/// `pricing_source` of a price the operator configured, for sellers without a price API.
pub const CONFIGURED_PRICING: &str = "configured";

/// Identity advertised by the native seller, without guessed region aliases.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnderlyingAllocation {
    pub cloud: String,
    pub sku: String,
    pub region: String,
}

/// An available whole-node offer, before the SDK applies its common ranking.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeOffer {
    pub provider: CloudProvider,
    pub native_id: String,
    pub instance_type: String,
    pub region: String,
    pub gpu_class: String,
    pub gpu_count: u32,
    pub hourly_cost_usd: f64,
    pub spot: bool,
    /// The price API's origin, or [`CONFIGURED_PRICING`] for an operator's price.
    pub pricing_source: String,
    pub underlying: Option<UnderlyingAllocation>,
}

/// Opaque candidate is returned unchanged to `create_managed`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderQuote {
    #[serde(flatten)]
    pub offer: NativeOffer,
    pub candidate: String,
    pub family: Option<String>,
    pub arm: Option<String>,
    pub output_tokens_per_second: Option<f64>,
    pub usd_per_million_output_tokens: Option<f64>,
    pub measurement: Option<MeasurementReceipt>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize)]
pub struct ProviderFailure {
    pub provider: CloudProvider,
    pub code: ProviderErrorCode,
    /// The provider's own words for the refusal, bounded; absent when the adapter gave none or the failure
    /// was the caller's. On 2026-12-01 about forty-five GPU lease failures across two providers recorded only
    /// their codes: the adapters held the response bodies and dropped them at the enum boundary.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

/// The longest provider detail kept on the wire; enough for a status line, never a response body.
pub const PROVIDER_FAILURE_DETAIL_MAX: usize = 500;

impl ProviderFailure {
    pub fn new(code: ProviderErrorCode) -> Self {
        Self {
            provider: CloudProvider::VastAi,
            code,
            detail: String::new(),
        }
    }
}

/// The code plus the adapter's words: an `HttpError` is a provider that answered and said why.
impl From<crate::Error> for ProviderFailure {
    fn from(error: crate::Error) -> Self {
        use crate::Error as E;
        match error {
            E::HttpError(message) => Self {
                detail: message.chars().take(PROVIDER_FAILURE_DETAIL_MAX).collect(),
                ..Self::new(ProviderErrorCode::ProviderError)
            },
            other => Self::new(ProviderErrorCode::from(other)),
        }
    }
}

impl From<ProviderErrorCode> for ProviderFailure {
    fn from(code: ProviderErrorCode) -> Self {
        Self::new(code)
    }
}

/// Public audit counters and commitments, deliberately not an execution recipe.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeasurementReceipt {
    pub weights_manifest_sha256: String,
    pub raw_result_sha256: String,
    pub measured_at: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub elapsed_ms: u64,
    pub concurrency: u32,
    pub tp: u32,
    pub replicas: u32,
}

impl From<&blueprint_core::resources::ThroughputMeasurement> for MeasurementReceipt {
    fn from(row: &blueprint_core::resources::ThroughputMeasurement) -> Self {
        Self {
            weights_manifest_sha256: row.weights_manifest_sha256.clone(),
            raw_result_sha256: row.raw_result_sha256.clone(),
            measured_at: row.measured_at.clone(),
            input_tokens: row.input_tokens,
            output_tokens: row.output_tokens,
            elapsed_ms: row.elapsed_ms,
            concurrency: row.concurrency,
            tp: row.tp,
            replicas: row.replicas,
        }
    }
}

/// Failed providers remain visible beside the full ranked priced list.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize)]
pub struct QuoteSet {
    pub quotes: Vec<ProviderQuote>,
    pub errors: Vec<ProviderFailure>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagedResourceKind {
    Instance,
    Template,
    Volume,
    Firewall,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagedResource {
    pub instance: ProvisionedInstance,
    pub namespace: String,
    pub lease_id: String,
    pub request_fingerprint: Option<String>,
    pub kind: ManagedResourceKind,
    pub worker_url: Option<String>,
    pub endpoint_url: Option<String>,
    pub ssh_endpoint: Option<String>,
    /// Advertised by the native SKU/listing; device attestation is separate.
    pub gpu_class: Option<String>,
    pub gpu_count: Option<u32>,
    pub gpu_vram_gb: Option<u32>,
    pub hourly_cost_usd: Option<f64>,
    pub created_at: Option<chrono::DateTime<chrono::Utc>>,
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
    pub preempted: bool,
}

impl ManagedResource {
    pub fn is_present(&self) -> bool {
        !matches!(self.instance.status, InstanceStatus::Terminated)
    }

    /// A present object carrying exactly this lease identity.
    pub fn held_by(&self, identity: &blueprint_core::resources::ManagedLeaseIdentity) -> bool {
        self.namespace == identity.namespace
            && self.lease_id == identity.lease_id
            && self.is_present()
    }
}
