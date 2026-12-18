//! 设备选择 + governance preview 集成测试（本轮只写码，未编译/未运行）。
//! 所有时间显式给出，不依赖系统时钟；不访问网络/用户目录。

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use kitx_capability_index::*;
use kitx_governance::{
    Authorizer, Constraints, Grant, GrantStore, Principal, ResourceKind, ResourcePattern,
};
use kitx_kernel::{CatalogueEntry, PermissionRequirement};
use kitx_remote::directory::RemoteCapabilityEntry;
use kitx_standard::contract::Standard;
use kitx_standard::json::{parse_json, JsonValue};

const T0: i64 = 1_900_000_000_000;

fn standard() -> Standard {
    Standard::new(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../standard"))
}

fn image_manifest() -> JsonValue {
    let path = standard()
        .root
        .join("samples")
        .join("providers")
        .join("kitx.contrib.image.provider.json");
    parse_json(&fs::read_to_string(path).expect("fixture manifest")).expect("manifest json")
}

fn resize_contract_digest(index: &CapabilityIndex) -> String {
    index
        .get_contract_by_parts("kitx.image.resize", 1)
        .expect("resize contract")
        .digest
        .clone()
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

fn image_resource() -> ResourcePattern {
    ResourcePattern::new(ResourceKind::Media, "image/*").expect("media pattern")
}

fn authorizer_for(subject: &Principal, grant_id: &str) -> Authorizer {
    let grant = Grant::new(
        grant_id,
        subject.clone(),
        subject.clone(),
        vec!["kitx.image.resize@1".to_string()],
        vec![image_resource()],
    );
    let store = Arc::new(GrantStore::new());
    store.insert(grant).expect("valid fixture grant");
    Authorizer::new(store)
}

fn index_with_two_devices() -> CapabilityIndex {
    let mut index = CapabilityIndex::new("dev-pc");
    index
        .ingest_standard_contracts(&standard())
        .expect("standard contracts load");
    index
        .ingest_local_manifest(&image_manifest())
        .expect("manifest accepted");
    let catalogue_entry = resize_catalogue_entry(&index, true);
    index.ingest_local_catalogue(&[catalogue_entry]);
    index.register_device(
        DeviceInfo::new("dev-pc")
            .with_display_name("我的电脑")
            .with_kind(DeviceKind::Desktop)
            .with_os("windows")
            .with_arch("x86_64"),
    );
    index.register_device(
        DeviceInfo::new("aaa-phone")
            .with_display_name("手机")
            .with_kind(DeviceKind::Phone)
            .with_os("android")
            .with_arch("aarch64"),
    );
    let digest = resize_contract_digest(&index);
    index.ingest_remote_entries(&[RemoteCapabilityEntry {
        node_id: "aaa-phone".to_string(),
        capability: "kitx.image.resize".to_string(),
        major: 1,
        contract_digest: digest,
        summary: "把图像缩放到指定尺寸".to_string(),
        available: true,
        unavailable_reason: None,
        effects: "reads".to_string(),
        permissions: vec!["resource.read".to_string()],
        last_seen_unix_ms: T0,
    }]);
    index
}

#[test]
fn selects_preferred_desktop_with_authorization_preview_and_reasons() {
    let index = index_with_two_devices();
    let key = CapabilityKey::new("kitx.image.resize", 1);
    let subject = Principal::agent_session("agent-select");
    let authorizer = authorizer_for(&subject, "grant-select-resize");
    let request = SelectionRequest::new()
        .with_principal(subject)
        .with_now_ms(T0)
        .with_preferred_kind(DeviceKind::Desktop);

    let outcome = index.select_device(&key, &request, Some(&authorizer));
    assert_eq!(outcome.candidates.len(), 2);
    let chosen = outcome.chosen.as_ref().expect("a desktop offer is chosen");
    assert_eq!(chosen.offer.device_id, "dev-pc");
    assert_eq!(chosen.device.kind, DeviceKind::Desktop);
    assert_eq!(chosen.authorization, AuthorizationView::Allowed);
    assert_eq!(chosen.rank, Some(1));
    assert!(chosen
        .reasons
        .iter()
        .any(|reason| reason.contains("首选设备类别")));
    assert_eq!(outcome.chosen_device_id(), Some("dev-pc"));
    assert!(outcome.explanation.contains("dev-pc"));
    assert!(outcome.explanation.contains("授权预检通过"));
    assert!(outcome.rejected.is_empty());
}

#[test]
fn denied_authorization_excludes_all_offers_with_permission_code() {
    let index = index_with_two_devices();
    let key = CapabilityKey::new("kitx.image.resize", 1);
    let someone_else = Principal::agent_session("agent-without-grant");
    let authorizer = authorizer_for(
        &Principal::agent_session("agent-select"),
        "grant-select-resize",
    );
    let request = SelectionRequest::new()
        .with_principal(someone_else)
        .with_now_ms(T0);

    let outcome = index.select_device(&key, &request, Some(&authorizer));
    assert!(outcome.chosen.is_none());
    assert!(outcome.candidates.is_empty());
    assert_eq!(outcome.rejected.len(), 2);
    for rejected in &outcome.rejected {
        match &rejected.authorization {
            AuthorizationView::Denied { code, .. } => assert_eq!(code, "permission.denied"),
            other => panic!("expected denied authorization, got {:?}", other),
        }
        assert!(rejected
            .reasons
            .iter()
            .any(|reason| reason.contains("authorization_denied")));
    }
    assert!(outcome.explanation.contains("authorization_denied"));
}

#[test]
fn approval_required_is_kept_or_excluded_by_policy() {
    let index = index_with_two_devices();
    let key = CapabilityKey::new("kitx.image.resize", 1);
    let subject = Principal::agent_session("agent-approval");
    let store = Arc::new(GrantStore::new());
    let grant = Grant::new(
        "grant-approval-resize",
        subject.clone(),
        subject.clone(),
        vec!["kitx.image.resize@1".to_string()],
        vec![image_resource()],
    )
    .with_constraints(Constraints {
        require_approval: true,
        ..Constraints::default()
    });
    store.insert(grant).expect("valid approval fixture");
    let authorizer = Authorizer::new(store);

    let permissive = SelectionRequest::new()
        .with_principal(subject.clone())
        .with_now_ms(T0)
        .with_preferred_kind(DeviceKind::Desktop);
    let outcome = index.select_device(&key, &permissive, Some(&authorizer));
    let chosen = outcome
        .chosen
        .as_ref()
        .expect("approval-required candidate is allowed");
    assert_eq!(chosen.authorization, AuthorizationView::ApprovalRequired);
    assert!(chosen
        .reasons
        .iter()
        .any(|reason| reason.contains("需审批")));

    let strict = SelectionRequest::new()
        .with_principal(subject)
        .with_now_ms(T0)
        .with_allow_approval_required(false);
    let outcome = index.select_device(&key, &strict, Some(&authorizer));
    assert!(outcome.chosen.is_none());
    assert_eq!(outcome.rejected.len(), 2);
    for rejected in &outcome.rejected {
        assert_eq!(rejected.authorization, AuthorizationView::ApprovalRequired);
        assert!(rejected
            .reasons
            .iter()
            .any(|reason| reason.contains("approval_required_not_allowed")));
    }
}

#[test]
fn unavailable_offer_and_platform_filters_are_reported_with_reasons() {
    let mut index = CapabilityIndex::new("dev-pc");
    index
        .ingest_standard_contracts(&standard())
        .expect("standard contracts load");
    index
        .ingest_local_manifest(&image_manifest())
        .expect("manifest accepted");
    let catalogue_entry = resize_catalogue_entry(&index, false);
    index.ingest_local_catalogue(&[catalogue_entry]);
    index.register_device(
        DeviceInfo::new("dev-pc")
            .with_kind(DeviceKind::Desktop)
            .with_os("windows"),
    );
    let key = CapabilityKey::new("kitx.image.resize", 1);
    let request = SelectionRequest::new().with_now_ms(T0);

    let outcome = index.select_device(&key, &request, None);
    assert!(outcome.chosen.is_none());
    assert_eq!(outcome.rejected.len(), 1);
    let reason = &outcome.rejected[0].reasons[0];
    assert!(reason.contains("offer_unavailable"));
    assert!(reason.contains("provider_not_started"));
    assert_eq!(
        outcome.rejected[0].authorization,
        AuthorizationView::NotEvaluated {
            note: "未提供 Authorizer，未进行授权预检".to_string()
        }
    );

    let available_entry = resize_catalogue_entry(&index, true);
    index.ingest_local_catalogue(&[available_entry]);
    let platform_request = SelectionRequest::new()
        .with_now_ms(T0)
        .with_platform("linux");
    let outcome = index.select_device(&key, &platform_request, None);
    assert_eq!(outcome.rejected.len(), 1);
    // 设备 OS 已知时不因 provider 声明支持 linux 而误配（manifest 确实声明了 linux）。
    assert!(outcome.rejected[0].reasons[0].contains("platform_mismatch"));
}

#[test]
fn stale_remote_advertisement_is_excluded_when_freshness_required() {
    let mut index = CapabilityIndex::new("dev-pc");
    index
        .ingest_standard_contracts(&standard())
        .expect("standard contracts load");
    let digest = resize_contract_digest(&index);
    index.ingest_remote_entries(&[RemoteCapabilityEntry {
        node_id: "aaa-phone".to_string(),
        capability: "kitx.image.resize".to_string(),
        major: 1,
        contract_digest: digest,
        summary: "把图像缩放到指定尺寸".to_string(),
        available: true,
        unavailable_reason: None,
        effects: "reads".to_string(),
        permissions: Vec::new(),
        last_seen_unix_ms: T0 - 120_000,
    }]);
    index.register_device(DeviceInfo::new("aaa-phone").with_kind(DeviceKind::Phone));
    let key = CapabilityKey::new("kitx.image.resize", 1);
    let request = SelectionRequest::new()
        .with_now_ms(T0)
        .with_max_advertisement_age_ms(60_000);
    let outcome = index.select_device(&key, &request, None);
    assert!(outcome.chosen.is_none());
    assert!(outcome.rejected[0].reasons[0].contains("stale_advertisement"));
}
