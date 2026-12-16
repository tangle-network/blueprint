//! Public request against a synthetic native peer; no live secret or stock claim.
use blueprint_remote_providers::{
    CloudProvider, CloudProvisioner, ResourceSpec, managed::ManagedLeaseIdentity,
};
use serde_json::{Value, json};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path, path_regex},
};

async fn native_peer(uncertain_attach: bool) -> MockServer {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let peer = MockServer::start().await;
    let native = std::sync::Arc::new(std::sync::Mutex::new(Value::Null));
    let listed = native.clone();
    Mock::given(method("GET"))
        .and(path("/v1/instances/"))
        .respond_with(move |_: &wiremock::Request| {
            let instance = listed.lock().unwrap();
            let instances = if instance.is_null() {
                vec![]
            } else {
                vec![instance.clone()]
            };
            ResponseTemplate::new(200)
                .set_body_json(json!({"instances":instances,"next_token":null}))
        })
        .mount(&peer)
        .await;
    // Like Vast, every search answers one ask per machine and picks it anew: 7001, then 7002, ...
    let searches = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    Mock::given(method("POST")).and(path("/bundles/"))
        .respond_with(move |_: &wiremock::Request| {
            let ask = 7001 + searches.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            ResponseTemplate::new(200).set_body_json(json!({"offers":[{
            "id":ask,"machine_id":900,"gpu_name":"B200","num_gpus":8,"dph_total":150.0,"min_bid":129.0,"storage_total_cost":1.0,
            "reliability2":0.999,"verified":true,"rentable":true,"rented":false,
            "cpu_cores_effective":128,"cpu_ram":2048000,"disk_space":4096,"geolocation":"synthetic-region"
        }]}))}).mount(&peer).await;
    let created = native.clone();
    Mock::given(method("PUT")).and(path_regex(r"^/asks/70\d\d/$"))
        .respond_with(move |request: &wiremock::Request| {
            let body:Value=request.body_json().unwrap();
            // Live Vast, 16 Dec 2026, to a 304-character label: HTTP 400 and this body.
            if body["label"].as_str().is_none_or(|label| label.len() > 256) {
                return ResponseTemplate::new(400).set_body_json(json!({"success":false,"error":"invalid_args","msg":"error 400/3471:  Invalid args:  len(image) > 1024, or len(args) > 16384, or len(label) > 256"}));
            }
            *created.lock().unwrap()=json!({"id":8001,"label":body["label"],"image_runtype":body["runtype"],"actual_status":"running","intended_status":"running","gpu_name":"B200","num_gpus":8,"dph_total":150.0,"geolocation":"synthetic-region"});
            ResponseTemplate::new(200).set_body_json(json!({"success":true,"new_contract":8001}))
        }).mount(&peer).await;
    Mock::given(method("GET"))
        .and(path("/instances/8001/"))
        .respond_with(move |_: &wiremock::Request| {
            ResponseTemplate::new(200)
                .set_body_json(json!({"instances":native.lock().unwrap().clone()}))
        })
        .mount(&peer)
        .await;
    let keys = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let uncertain = std::sync::atomic::AtomicBool::new(uncertain_attach);
    Mock::given(path("/instances/8001/ssh/"))
        .respond_with(move |request: &wiremock::Request| {
            let mut keys = keys.lock().unwrap();
            if request.method == "POST" {
                let body: Value = request.body_json().unwrap();
                let key = body["ssh_key"].as_str().unwrap().to_owned();
                assert!(
                    !keys.contains(&key),
                    "completion must verify an existing assignment before retrying mutation"
                );
                keys.push(key);
                if uncertain.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    return ResponseTemplate::new(503)
                        .set_body_string("synthetic-provider-secret-body");
                }
                ResponseTemplate::new(200).set_body_json(json!({"success":true}))
            } else {
                assert_eq!(request.method, "GET");
                let encoded = serde_json::to_string(
                    &keys
                        .iter()
                        .map(|key| json!({"id":1,"name":"synthetic","public_key":key}))
                        .collect::<Vec<_>>(),
                )
                .unwrap();
                ResponseTemplate::new(200).set_body_json(json!({"success":true,"ssh_keys":encoded}))
            }
        })
        .mount(&peer)
        .await;
    peer
}

#[tokio::test]
async fn vast_preserves_the_callers_native_environment_map() {
    let peer = native_peer(false).await;
    let credentials = serde_json::from_value(
        json!({"provider":"vast-ai","api_key":"synthetic-provider-key","endpoint":peer.uri()}),
    )
    .unwrap();
    let provisioner = CloudProvisioner::from_credentials(vec![credentials]).unwrap();
    let mut spec = ResourceSpec::basic();
    spec.gpu_class = Some("nvidia-b200".into());
    spec.gpu_count = Some(8);
    spec.image = Some("example.invalid/workload:v1".into());
    spec.ownership = Some(ManagedLeaseIdentity {
        namespace: "synthetic-cell".into(),
        lease_id: "native-env".into(),
    });
    spec.lease_duration_secs = Some(3600);
    spec.ports = vec![8000];
    spec.env.insert(
        "CALLER_CONFIG".into(),
        "literal spaces = $token; 'quote'".into(),
    );
    spec.command = Some(vec!["--listen".into(), "0.0.0.0:8000".into()]);
    spec.validate().unwrap();
    provisioner
        .provision_with_requirements(CloudProvider::VastAi, &spec, "synthetic-region", false)
        .await
        .unwrap();
    let requests = peer.received_requests().await.unwrap();
    let rent: Value = requests
        .iter()
        .find(|request| request.method == "PUT")
        .unwrap()
        .body_json()
        .unwrap();
    assert_eq!(
        rent["env"],
        json!({"CALLER_CONFIG":"literal spaces = $token; 'quote'","-p 8000:8000":"1"})
    );
    assert_eq!(rent["args"], json!(["--listen", "0.0.0.0:8000"]));
    assert!(!rent.to_string().contains("synthetic-provider-key"));
}

#[tokio::test]
async fn vast_accepts_native_bids_above_128_within_the_callers_cap() {
    let peer = native_peer(false).await;
    let credentials = serde_json::from_value(
        json!({"provider":"vast-ai","api_key":"synthetic-provider-key","endpoint":peer.uri()}),
    )
    .unwrap();
    let provisioner = CloudProvisioner::from_credentials(vec![credentials]).unwrap();
    let mut spec = ResourceSpec::basic();
    spec.gpu_class = Some("nvidia-b200".into());
    spec.gpu_count = Some(8);
    spec.allow_spot = true;
    spec.max_hourly_cost_usd = Some(140.0);
    let book = provisioner.quotes(&spec).await.unwrap();
    assert_eq!(
        book.quotes.len(),
        1,
        "synthetic native bid129 plus storage1 is selectable under cap140; no live stock claim"
    );
    assert!(book.quotes[0].offer.spot);
    assert_eq!(
        book.quotes[0].offer.hourly_cost_usd.to_bits(),
        130.0_f64.to_bits()
    );
    spec.max_hourly_cost_usd = Some(129.0);
    assert!(provisioner.quotes(&spec).await.unwrap().quotes.is_empty());
    spec.max_hourly_cost_usd = Some(140.0);
    spec.allow_spot = false;
    assert!(provisioner.quotes(&spec).await.unwrap().quotes.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn vast_attaches_the_requested_instance_key_and_preserves_explicit_workload_argv() {
    let peer = native_peer(true).await;
    let credentials = serde_json::from_value(
        json!({"provider":"vast-ai","api_key":"synthetic-provider-key","endpoint":peer.uri()}),
    )
    .unwrap();
    let provisioner = CloudProvisioner::from_credentials(vec![credentials]).unwrap();
    let mut spec = ResourceSpec::basic();
    spec.gpu_class = Some("nvidia-b200".into());
    spec.gpu_count = Some(8);
    spec.image = Some("example.invalid/workload:v1".into());
    spec.ownership = Some(ManagedLeaseIdentity {
        namespace: "synthetic-cell".into(),
        lease_id: "native-ssh".into(),
    });
    spec.lease_duration_secs = Some(3600);
    let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBERERERERERERERERERERERERERERERERERERERERER synthetic-public-key";
    spec.ssh_public_key = Some(format!(" \t{key}\r\n"));
    let literal = "spaces $token; 'quote'";
    spec.command = Some(vec!["/usr/bin/printf".into(), "%s".into(), literal.into()]);
    let first = provisioner
        .provision_with_requirements(CloudProvider::VastAi, &spec, "synthetic-region", false)
        .await;
    assert!(
        matches!(
            first,
            Err(blueprint_remote_providers::Error::Provider(
                blueprint_remote_providers::managed::ProviderErrorCode::Indeterminate
            ))
        ),
        "an uncertain attachment must not grant ready access: {first:?}"
    );
    assert_eq!(
        provisioner
            .list_managed("synthetic-cell")
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        provisioner
            .list_managed("other-cell")
            .await
            .unwrap()
            .is_empty()
    );
    provisioner
        .provision_with_requirements(CloudProvider::VastAi, &spec, "synthetic-region", false)
        .await
        .unwrap();
    let requests = peer.received_requests().await.unwrap();
    let rent: Value = requests
        .iter()
        .find(|r| r.method == "PUT")
        .unwrap()
        .body_json()
        .unwrap();
    assert_eq!(rent["runtype"], "ssh_direc ssh_proxy");
    assert!(
        rent.get("args").is_none(),
        "SSH startup must carry the explicit workload without mixing incompatible launch modes"
    );
    let attach: Value = requests
        .iter()
        .find(|r| r.method == "POST" && r.url.path() == "/instances/8001/ssh/")
        .expect("caller key must reach the instance-scoped API")
        .body_json()
        .unwrap();
    assert_eq!(attach, json!({"ssh_key":key.rsplit_once(' ').unwrap().0}));
    assert!(!requests.iter().any(|r| r.url.path() == "/ssh/"));
    let output = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(rent["onstart"].as_str().unwrap())
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, literal.as_bytes());
    assert!(output.stderr.is_empty());
    provisioner
        .provision_with_requirements(CloudProvider::VastAi, &spec, "synthetic-region", false)
        .await
        .unwrap();
    assert_eq!(
        peer.received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.method == "POST" && r.url.path() == "/instances/8001/ssh/")
            .count(),
        1
    );
    spec.command = None;
    let result = provisioner
        .provision_with_requirements(CloudProvider::VastAi, &spec, "synthetic-region", false)
        .await;
    assert!(matches!(
        result,
        Err(blueprint_remote_providers::Error::Provider(
            blueprint_remote_providers::managed::ProviderErrorCode::Unsupported
        ))
    ));
    assert_eq!(
        peer.received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.method == "PUT")
            .count(),
        1
    );
}

fn rental_spec(lease_id: &str) -> ResourceSpec {
    let mut spec = ResourceSpec::basic();
    spec.gpu_class = Some("nvidia-b200".into());
    spec.gpu_count = Some(8);
    spec.image = Some("example.invalid/workload:v1".into());
    // The orchestrator's own shape: namespace `<environment>-<cell>`, lease `gpu_<uuid>`.
    spec.ownership = Some(ManagedLeaseIdentity {
        namespace: "production-eu1".into(),
        lease_id: format!("gpu_{lease_id:0>36}"),
    });
    spec.lease_duration_secs = Some(3600);
    spec.validate().unwrap();
    spec
}

/// Vast's search names a different ask for the same machine on each call. Every compute.gpu lease from 27 Nov
/// to 16 Dec 2026 failed `no_stock` here: create re-searched and demanded the quoted ask id.
#[tokio::test]
async fn vast_rents_the_quoted_machine_when_its_search_names_another_ask() {
    let peer = native_peer(false).await;
    let credentials = serde_json::from_value(
        json!({"provider":"vast-ai","api_key":"synthetic-provider-key","endpoint":peer.uri()}),
    )
    .unwrap();
    let provisioner = CloudProvisioner::from_credentials(vec![credentials]).unwrap();
    let spec = rental_spec("rotating-ask");
    let book = provisioner.quotes(&spec).await.unwrap();
    assert_eq!(book.quotes.len(), 1);
    let rented = provisioner
        .create_managed(&spec, &book.quotes[0].candidate)
        .await
        .expect("the quoted machine is still offered under another ask id");
    assert_eq!(rented.instance.id, "8001");
    assert_eq!(
        Some((rented.namespace.clone(), rented.lease_id.clone())),
        spec.ownership.map(|o| (o.namespace, o.lease_id)),
        "the label Vast stored names the lease"
    );
    let requests = peer.received_requests().await.unwrap();
    let rents: Vec<_> = requests.iter().filter(|r| r.method == "PUT").collect();
    assert_eq!(rents.len(), 1, "one rental");
    assert_eq!(
        rents[0].url.path(),
        "/asks/7002/",
        "create rents the ask its own search saw, not the quote's"
    );
}

/// A lease whose label cannot fit Vast's 256 characters is refused before any rent, not sent to be refused.
#[tokio::test]
async fn vast_refuses_a_label_it_cannot_fit_before_renting() {
    let peer = native_peer(false).await;
    let credentials = serde_json::from_value(
        json!({"provider":"vast-ai","api_key":"synthetic-provider-key","endpoint":peer.uri()}),
    )
    .unwrap();
    let provisioner = CloudProvisioner::from_credentials(vec![credentials]).unwrap();
    let mut spec = rental_spec("long-namespace");
    spec.ownership.as_mut().unwrap().namespace = "n".repeat(100);
    let book = provisioner.quotes(&spec).await.unwrap();
    let refused = provisioner
        .create_managed(&spec, &book.quotes[0].candidate)
        .await
        .unwrap_err();
    assert_eq!(
        blueprint_remote_providers::ProviderFailure::from(refused).code,
        blueprint_remote_providers::ProviderErrorCode::InvalidRequest
    );
    let requests = peer.received_requests().await.unwrap();
    assert!(
        requests.iter().all(|r| r.method != "PUT"),
        "no rent was sent"
    );
}

/// Vast enforces a minimum interval per endpoint and sends no Retry-After. Completion reads the instance right
/// after the status read does, so a single 429 there failed a lease that had already rented its machine.
#[tokio::test]
async fn vast_rides_out_a_throttled_instance_read() {
    let peer = native_peer(false).await;
    Mock::given(method("GET"))
        .and(path("/instances/8001/"))
        .respond_with(ResponseTemplate::new(429).set_body_string("API requests too frequent"))
        .with_priority(1)
        .up_to_n_times(1)
        .mount(&peer)
        .await;
    let credentials = serde_json::from_value(
        json!({"provider":"vast-ai","api_key":"synthetic-provider-key","endpoint":peer.uri()}),
    )
    .unwrap();
    let provisioner = CloudProvisioner::from_credentials(vec![credentials]).unwrap();
    let spec = rental_spec("throttled-read");
    let book = provisioner.quotes(&spec).await.unwrap();
    provisioner
        .create_managed(&spec, &book.quotes[0].candidate)
        .await
        .expect("one throttled read is resent after a pause");
    let requests = peer.received_requests().await.unwrap();
    assert_eq!(
        requests.iter().filter(|r| r.method == "PUT").count(),
        1,
        "the rental is not repeated"
    );
    assert!(
        requests
            .iter()
            .filter(|r| r.method == "GET" && r.url.path() == "/instances/8001/")
            .count()
            >= 2,
        "the throttled read was resent"
    );
}

/// A rent refused with a 4xx says why: the 16 Dec 2026 compute.gpu attempts recorded a bare `provider_error`.
#[tokio::test]
async fn vast_carries_the_reason_of_a_refused_rent() {
    let peer = native_peer(false).await;
    let refusal = json!({"success":false,"error":"invalid_args","msg":"synthetic\n refusal"});
    Mock::given(method("PUT"))
        .and(path_regex(r"^/asks/\d+/$"))
        .respond_with(ResponseTemplate::new(400).set_body_json(refusal))
        .with_priority(1)
        .mount(&peer)
        .await;
    let credentials = serde_json::from_value(
        json!({"provider":"vast-ai","api_key":"synthetic-provider-key","endpoint":peer.uri()}),
    )
    .unwrap();
    let provisioner = CloudProvisioner::from_credentials(vec![credentials]).unwrap();
    let spec = rental_spec("refused-rent");
    let book = provisioner.quotes(&spec).await.unwrap();
    let refused = provisioner
        .create_managed(&spec, &book.quotes[0].candidate)
        .await
        .unwrap_err();
    let failure = blueprint_remote_providers::ProviderFailure::from(refused);
    assert_eq!(
        failure.code,
        blueprint_remote_providers::ProviderErrorCode::ProviderError
    );
    assert_eq!(failure.detail, "HTTP 400: invalid_args: synthetic refusal");
}
