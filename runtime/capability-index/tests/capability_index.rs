//! Capability Index 集成测试（本轮只写码，未编译/未运行；排期命令见 crate README）。
//! 不联网、不读写用户目录；standard 样例通过仓库内相对路径读取。

use std::fs;
use std::path::PathBuf;

use kitx_capability_index::*;
use kitx_kernel::{CatalogueEntry, PermissionRequirement};
use kitx_remote::RemoteDirectory;
use kitx_standard::contract::Standard;
use kitx_standard::json::{parse_json, JsonValue};
use kitx_standard::kcj::document_digest;

const T0: i64 = 1_900_000_000_000;

fn standard() -> Standard {
    Standard::new(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../standard"))
}

fn standard_index() -> CapabilityIndex {
    let mut index = CapabilityIndex::new("dev-pc");
    let count = index
        .ingest_standard_contracts(&standard())
        .expect("standard contracts load");
    assert!(
        count >= 3,
        "expected at least 3 standard contracts, got {}",
        count
    );
    index
}

fn image_manifest() -> JsonValue {
    let path = standard()
        .root
        .join("samples")
        .join("providers")
        .join("kitx.contrib.image.provider.json");
    parse_json(&fs::read_to_string(path).expect("fixture manifest")).expect("manifest json")
}

fn resize_catalogue_entry(index: &CapabilityIndex, available: bool) -> CatalogueEntry {
    let contract = index
        .get_contract_by_parts("kitx.image.resize", 1)
        .expect("resize contract indexed");
    CatalogueEntry {
        capability: "kitx.image.resize".to_string(),
        major: 1,
        contract_digest: contract.digest.clone(),
        contract_minor: contract.minor,
        contract_status: contract.status,
        summary: contract.summary.clone(),
        provider_id: Some("kitx.contrib.image".to_string()),
        provider_version: Some("2.1.0".to_string()),
        available,
        unavailable_reason: if available {
            None
        } else {
            Some("provider_not_started".to_string())
        },
        test_only: false,
        deprecated: false,
        effects: contract.semantics.effects,
        idempotency: contract.semantics.idempotency,
        cancellation: contract.semantics.cancellation,
        approval: contract.semantics.approval,
        permissions: contract
            .permissions
            .iter()
            .map(|permission| PermissionRequirement {
                scope: permission.scope.clone(),
                resource: permission.resource.clone(),
            })
            .collect(),
        default_deadline_ms: contract.semantics.default_deadline_ms,
        max_deadline_ms: contract.semantics.max_deadline_ms,
    }
}

#[test]
fn indexes_standard_contracts_and_generates_json_schema() {
    let index = standard_index();
    // 3 份 M1 契约 + 3 份 M4 验收场景契约（2026-12-18）。
    assert_eq!(index.len(), 6);
    let key = CapabilityKey::new("kitx.image.resize", 1);
    let schema = index.get_capability_schema(&key).expect("resize schema");
    assert_eq!(schema.capability_id, "kitx.image.resize@1");
    assert_eq!(schema.name, "kitx_image_resize_v1");
    assert_eq!(schema.closed_world, true);
    assert!(schema.description.contains("把图像缩放到指定尺寸"));

    let root = &schema.input_schema;
    assert_eq!(
        root.lookup("type").and_then(JsonValue::as_str),
        Some("object")
    );
    assert_eq!(
        root.lookup("additionalProperties")
            .and_then(JsonValue::as_bool),
        Some(false)
    );
    let required = root
        .lookup("required")
        .and_then(JsonValue::as_array)
        .expect("resize required fields");
    assert!(required.iter().any(|value| value.as_str() == Some("image")));
    assert!(required.iter().any(|value| value.as_str() == Some("size")));
    assert!(!required
        .iter()
        .any(|value| value.as_str() == Some("format")));

    let properties = root.lookup("properties").expect("resize properties");
    let image = properties.lookup("image").expect("image property");
    assert_eq!(
        image.lookup("type").and_then(JsonValue::as_str),
        Some("object")
    );
    // ResourceRef 是对象，不是裸字符串/字节。
    assert!(image
        .lookup("properties")
        .and_then(|value| value.lookup("digest"))
        .is_some());
    let size = properties.lookup("size").expect("size property");
    assert_eq!(
        size.lookup("type").and_then(JsonValue::as_str),
        Some("object")
    );
    let size_properties = size.lookup("properties").expect("size properties");
    assert!(size_properties.lookup("width").is_some());
    assert!(size_properties.lookup("height").is_some());

    let text = schema.input_schema_json();
    parse_json(&text).expect("input schema is valid JSON text");

    let info = index
        .get_capability_schema_by_id("kitx.system.info@1")
        .expect("system info schema");
    assert_eq!(info.name, "kitx_system_info_v1");
    let include_process_required = info
        .input_schema
        .lookup("required")
        .and_then(JsonValue::as_array)
        .map(|values| {
            values
                .iter()
                .any(|value| value.as_str() == Some("includeProcess"))
        })
        .unwrap_or(false);
    assert!(
        !include_process_required,
        "optional includeProcess must not be required"
    );

    assert!(index
        .get_capability_schema_by_id("kitx.image.resize@2")
        .is_none());
    assert!(index
        .get_capability_schema_by_id("not-a-capability-id")
        .is_none());
}

#[test]
fn tool_definitions_keep_requested_order_and_skip_unknown() {
    let index = standard_index();
    let ids = vec![
        "kitx.system.info@1".to_string(),
        "kitx.missing.foo@1".to_string(),
        "kitx.image.resize@1".to_string(),
    ];
    let definitions = index.tool_definitions(&ids);
    assert_eq!(definitions.len(), 2);
    assert_eq!(definitions[0].capability_id, "kitx.system.info@1");
    assert_eq!(definitions[0].name, "kitx_system_info_v1");
    assert!(definitions[0].input_schema_json.contains("\"type\""));
    assert_eq!(definitions[1].capability_id, "kitx.image.resize@1");
    assert_eq!(definitions[1].name, "kitx_image_resize_v1");
    assert!(definitions[1].closed_world);

    assert!(index.tool_definition("kitx.missing.foo@1").is_none());
    assert!(index.tool_definition("kitx.image.resize@1").is_some());
}

#[test]
fn conflicting_contract_digest_is_rejected_without_clobbering() {
    let mut index = standard_index();
    let existing_digest = index
        .get_contract_by_parts("kitx.example.greet", 1)
        .expect("greet contract")
        .digest
        .clone();
    let mut changed = standard()
        .load_contract("kitx.example.greet", 1)
        .expect("greet fixture");
    if let JsonValue::Object(pairs) = &mut changed {
        for (key, value) in pairs.iter_mut() {
            if key == "summary" {
                *value = JsonValue::String("把姓名替换进另一句问候语".to_string());
            }
        }
    }
    let new_digest = document_digest(&changed).expect("recompute digest");
    if let JsonValue::Object(pairs) = &mut changed {
        for (key, value) in pairs.iter_mut() {
            if key == "digest" {
                *value = JsonValue::String(new_digest.clone());
            }
        }
    }

    match index.ingest_contract_document(&changed) {
        Err(IndexError::ContractConflict {
            capability_id,
            existing_digest: current,
            incoming_digest,
        }) => {
            assert_eq!(capability_id, "kitx.example.greet@1");
            assert_eq!(current, existing_digest);
            assert_eq!(incoming_digest, new_digest);
        }
        other => panic!("expected contract conflict, got {:?}", other),
    }
    assert_eq!(
        index
            .get_contract_by_parts("kitx.example.greet", 1)
            .expect("existing contract survives")
            .digest,
        existing_digest
    );
}

#[test]
fn manifest_and_local_catalogue_merge_into_one_offer() {
    let mut index = standard_index();
    let key = CapabilityKey::new("kitx.image.resize", 1);

    let report = index
        .ingest_local_manifest(&image_manifest())
        .expect("manifest accepted");
    assert_eq!(report.provider_id, "kitx.contrib.image");
    assert_eq!(report.provider_version, "2.1.0");
    assert_eq!(report.claims, 1);
    assert_eq!(report.linked_claims, 1);
    assert_eq!(report.unlinked_claims, 0);

    let entry = index.get_entry(&key).expect("resize entry");
    assert_eq!(entry.offers.len(), 1);
    let offer = &entry.offers[0];
    assert_eq!(offer.device_id, "dev-pc");
    assert_eq!(offer.location, Location::Local);
    assert_eq!(offer.provider_id.as_deref(), Some("kitx.contrib.image"));
    assert_eq!(offer.trust_level, Some(TrustLevel::Isolated));
    assert!(offer.platform_os.iter().any(|os| os == "windows"));
    assert!(!offer.available);
    assert_eq!(
        offer.unavailable_reason.as_deref(),
        Some("availability_not_observed")
    );
    assert!(offer.sources.contains(&OfferOrigin::ProviderManifest));
    assert!(!index.card(&key).expect("card").available);

    let catalogue_entry = resize_catalogue_entry(&index, true);
    assert_eq!(index.ingest_local_catalogue(&[catalogue_entry]), 1);
    let entry = index.get_entry(&key).expect("resize entry after catalogue");
    assert_eq!(entry.offers.len(), 1);
    let offer = &entry.offers[0];
    assert!(offer.available);
    assert_eq!(offer.unavailable_reason, None);
    assert!(offer.sources.contains(&OfferOrigin::LocalCatalogue));
    assert!(offer.sources.contains(&OfferOrigin::ProviderManifest));
    assert_eq!(offer.trust_level, Some(TrustLevel::Isolated));
    let card = index.card(&key).expect("card after catalogue");
    assert!(card.available);
    assert_eq!(card.available_devices, vec!["dev-pc".to_string()]);
    assert_eq!(card.providers, vec!["kitx.contrib.image@2.1.0".to_string()]);
}

#[test]
fn remote_directory_sync_replaces_remote_offers_only() {
    let mut index = standard_index();
    let key = CapabilityKey::new("kitx.image.resize", 1);
    let catalogue_entry = resize_catalogue_entry(&index, true);
    let mut directory = RemoteDirectory::new();
    directory.upsert_catalogue("aaa-phone", &[catalogue_entry], T0);

    let report = index.sync_remote_directory(&directory);
    assert_eq!(report.entries_seen, 1);
    assert_eq!(report.offers_added, 1);
    assert_eq!(report.offers_removed, 0);
    let entry = index.get_entry(&key).expect("resize entry");
    assert!(entry.offers.iter().any(|offer| {
        offer.device_id == "aaa-phone"
            && offer.location == Location::Remote
            && offer.available
            && offer.sources.contains(&OfferOrigin::RemoteDirectory)
            && offer.last_seen_unix_ms == Some(T0)
    }));

    directory.upsert_catalogue("aaa-phone", &[], T0 + 1000);
    let report = index.sync_remote_directory(&directory);
    assert_eq!(report.entries_seen, 0);
    assert_eq!(report.offers_added, 0);
    assert_eq!(report.offers_removed, 1);
    let entry = index.get_entry(&key).expect("resize entry after removal");
    assert!(entry
        .offers
        .iter()
        .all(|offer| offer.device_id != "aaa-phone"));
}

#[test]
fn search_and_gap_distinguish_missing_contract_from_missing_implementation() {
    let mut index = standard_index();
    let key = CapabilityKey::new("kitx.image.resize", 1);

    let result = index.search_capabilities(&CapabilityQuery::new("把图像缩放到指定尺寸"));
    assert!(result.matches.is_empty(), "no offer yet");
    // M4 起，这条查询还会词法命中 style-transfer / set-wallpaper 的契约文本（都还没有 offer）；
    // 关键不变量是：已命中的 resize 契约必须是 NoAvailableOffer 而不是 NoMatchingCapability。
    let resize_gap = result
        .gaps
        .iter()
        .find(|gap| gap.capability.as_deref() == Some("kitx.image.resize@1"))
        .expect("the query must point at the indexed resize contract");
    assert_eq!(resize_gap.reason, GapReason::NoAvailableOffer);
    assert!(result
        .gaps
        .iter()
        .all(|gap| gap.reason == GapReason::NoAvailableOffer));

    let catalogue_entry = resize_catalogue_entry(&index, true);
    index.ingest_local_catalogue(&[catalogue_entry]);
    let result = index.search_capabilities(&CapabilityQuery::new("把图像缩放到指定尺寸"));
    assert_eq!(result.matches.len(), 1, "gaps: {:?}", result.gaps);
    assert_eq!(result.matches[0].card.capability_id, "kitx.image.resize@1");
    assert!(result.matches[0].card.available);
    assert!(
        result
            .gaps
            .iter()
            .all(|gap| gap.capability.as_deref() != Some("kitx.image.resize@1")),
        "an available resize offer must no longer be reported as a gap"
    );

    // M4 正式契约落地后，这条意图对应的是「契约在但实现不可用」：由 NoMatchingCapability
    // 变为 NoAvailableOffer（gallery 提供照片、style-transfer 提供水彩/模型能力）。
    let result = index.search_capabilities(&CapabilityQuery::new("把手机照片用本地模型转成水彩画"));
    assert!(result.matches.is_empty());
    assert!(result
        .gaps
        .iter()
        .all(|gap| gap.reason == GapReason::NoAvailableOffer));
    assert!(result
        .gaps
        .iter()
        .any(|gap| { gap.capability.as_deref() == Some("kitx.gallery.latest-image@1") }));
    assert!(result
        .gaps
        .iter()
        .any(|gap| { gap.capability.as_deref() == Some("kitx.image.style-transfer@1") }));

    // 真正没有任何契约词法命中的查询仍然必须给 NoMatchingCapability（保留 gap 诊断覆盖）。
    let result = index.search_capabilities(&CapabilityQuery::new("校准天文望远镜赤道仪"));
    assert!(result.matches.is_empty());
    assert_eq!(result.gaps.len(), 1);
    assert_eq!(result.gaps[0].reason, GapReason::NoMatchingCapability);
    assert_eq!(result.gaps[0].capability, None);

    let need = CapabilityNeed::new("kitx.image.styleTransfer")
        .with_capability(CapabilityKey::new("kitx.image.styleTransfer", 1))
        .with_needed_input("image: ResourceRef<image/*>（手机最新照片）")
        .with_needed_output("image: ResourceRef<image/*>（水彩画）");
    let gap = index.explain_gap(&need).expect("style transfer is a gap");
    assert_eq!(gap.reason, GapReason::ContractMissing);
    assert_eq!(
        gap.capability.as_deref(),
        Some("kitx.image.styleTransfer@1")
    );
    assert!(gap.description.contains("kitx.image.styleTransfer@1"));
    assert_eq!(gap.needed_inputs.len(), 1);
    assert_eq!(gap.needed_outputs.len(), 1);
    assert!(gap
        .suggestions
        .iter()
        .any(|id| id.as_str() == "kitx.image.resize@1"));

    let available_need = CapabilityNeed::new("把图像缩放到指定尺寸").with_capability(key);
    assert!(index.explain_gap(&available_need).is_none());
}
