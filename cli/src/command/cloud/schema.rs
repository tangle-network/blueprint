//! Versioned process types. Domain types remain owned by core and remote-providers.
use blueprint_core::{gpu::GpuClass, resources::ManagedLeaseIdentity};
use blueprint_remote_providers::{
    CloudProvider, InstanceStatus, QuoteSet, ResourceSpec,
    managed::{ManagedResourceKind, ProviderCredentials, ProviderDescriptor, ProviderErrorCode},
};
use schemars::{JsonSchema, generate::SchemaSettings};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const SCHEMA_VERSION: u32 = 2;
/// Canonical input AND output ceiling, exported by catalog for process consumers.
pub const MAX_JSON_BYTES: usize = 1024 * 1024;

pub(super) trait VersionedRequest {
    fn version(&self) -> u32;
}

macro_rules! request {
    ($name:ident { $($field:ident : $ty:ty),* $(,)? }) => {
        #[derive(Deserialize, JsonSchema)]
        #[serde(deny_unknown_fields)]
        pub(super) struct $name {
            #[schemars(extend("const" = SCHEMA_VERSION))]
            pub schema_version: u32,
            pub credentials: Vec<ProviderCredentials>,
            $(pub $field: $ty),*
        }
        impl VersionedRequest for $name { fn version(&self) -> u32 { self.schema_version } }
    };
}
request!(QuoteRequest { spec: ResourceSpec });
request!(CreateRequest {
    state_dir: PathBuf,
    spec: ResourceSpec,
    candidate: String
});
request!(RecoverRequest {
    state_dir: PathBuf,
    spec: ResourceSpec
});
request!(StateRequest { state_dir: PathBuf });
request!(StatusRequest {
    state_dir: PathBuf,
    provider: CloudProvider,
    identity: ManagedLeaseIdentity,
    provider_id: String
});
request!(ListRequest {
    state_dir: PathBuf,
    namespace: String
});
request!(DestroyRequest { state_dir: PathBuf, provider: CloudProvider, identity: ManagedLeaseIdentity, provider_id: Option<String> });

/// A refusal as the process boundary reports it: the code every decision reads, and the provider's own
/// words when it gave any. `message` is the code's line; `detail` is why.
#[derive(Serialize, JsonSchema)]
pub(super) struct Failure {
    /// The provider that refused, when a provider did; a caller-side failure has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<CloudProvider>,
    pub code: ProviderErrorCode,
    pub message: &'static str,
    /// The provider's reason for the refusal, bounded; omitted when the failure was the caller's own.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// Reissuing a call never authorizes a new identity or a second rental.
    pub retryable: bool,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Success<T> {
    #[schemars(extend("const" = SCHEMA_VERSION))]
    pub schema_version: u32,
    #[schemars(extend("const" = true))]
    pub ok: bool,
    pub data: T,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Rejection {
    #[schemars(extend("const" = SCHEMA_VERSION))]
    pub schema_version: u32,
    #[schemars(extend("const" = false))]
    pub ok: bool,
    pub error: Failure,
}

/// Deliberate public projection: no native instance metadata, env or private access.
#[derive(Serialize, JsonSchema)]
pub(super) struct Resource {
    pub provider: CloudProvider,
    pub provider_id: String,
    pub instance_type: String,
    pub region: String,
    pub identity: ManagedLeaseIdentity,
    pub kind: ManagedResourceKind,
    pub status: InstanceStatus,
    pub preempted: bool,
    pub gpu_class: Option<String>,
    pub gpu_count: Option<u32>,
    pub gpu_vram_gb: Option<u32>,
    pub hourly_cost_usd: Option<f64>,
    pub created_at: Option<String>,
    pub expires_at: Option<String>,
    pub worker_url: Option<String>,
    pub endpoint_url: Option<String>,
    pub ssh_endpoint: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Resources {
    pub resources: Vec<Resource>,
}
#[derive(Serialize, JsonSchema)]
pub(super) struct Recovery {
    pub resource: Option<Resource>,
}
#[derive(Serialize, JsonSchema)]
pub(super) struct Destroyed {
    pub destroyed: bool,
}
#[derive(Serialize, JsonSchema)]
pub(super) struct Initialized {
    pub initialized: bool,
}

#[derive(Serialize, JsonSchema)]
pub(super) struct Catalog {
    pub gpus: Vec<GpuClass>,
    pub providers: Vec<ProviderDescriptor>,
    pub max_json_bytes: usize,
    pub boundary_schema: serde_json::Value,
    pub schema_sha256: String,
}

fn schema<T: JsonSchema>(settings: SchemaSettings) -> serde_json::Value {
    serde_json::to_value(settings.into_generator().into_root_schema_for::<T>())
        .expect("schema has a JSON representation")
}
fn request_schema<T: JsonSchema>() -> serde_json::Value {
    schema::<T>(SchemaSettings::draft2020_12().for_deserialize())
}
/// Schema of the complete response root, such as `Success<T>` or `Rejection`.
fn response_schema<T: JsonSchema>() -> serde_json::Value {
    schema::<T>(SchemaSettings::draft2020_12().for_serialize())
}

pub(super) fn boundary_schema() -> serde_json::Value {
    serde_json::json!({
        "schema_version": SCHEMA_VERSION,
        "max_json_bytes": MAX_JSON_BYTES,
        "requests": {
            "quote": request_schema::<QuoteRequest>(), "create": request_schema::<CreateRequest>(),
            "recover": request_schema::<RecoverRequest>(), "state-init": request_schema::<StateRequest>(),
            "status": request_schema::<StatusRequest>(), "list": request_schema::<ListRequest>(),
            "destroy": request_schema::<DestroyRequest>()
        },
        "responses": {
            "quote": response_schema::<Success<QuoteSet>>(), "create": response_schema::<Success<Resource>>(),
            "recover": response_schema::<Success<Recovery>>(), "state-init": response_schema::<Success<Initialized>>(),
            "status": response_schema::<Success<Resource>>(), "list": response_schema::<Success<Resources>>(),
            "destroy": response_schema::<Success<Destroyed>>(),
            "catalog": response_schema::<Success<Catalog>>(),
            "error": response_schema::<Rejection>()
        }
    })
}
