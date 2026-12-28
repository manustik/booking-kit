//! Fuzzes `Resource` JSON deserialization (resource kind slug, tenant/id UUIDs, timestamps,
//! policy and opaque metadata) plus policy validation and metadata serialization size checks.

#![no_main]

use booking_core::{Resource, ResourceKind};
use libfuzzer_sys::fuzz_target;

const MAX_INPUT_BYTES: usize = 64 * 1024;

fuzz_target!(|data: &[u8]| {
    if data.len() > MAX_INPUT_BYTES {
        return;
    }
    let Ok(resource) = serde_json::from_slice::<Resource>(data) else {
        return;
    };
    let _ = resource.policy.validate();
    let _ = resource.kind.as_str().len();
    let _ = resource.name.chars().count();
    let _ = serde_json::to_string(&resource.metadata).map(|s| s.len());
    if let Some(kind) = resource
        .metadata
        .get("kind")
        .and_then(|value| value.as_str())
    {
        let _ = ResourceKind::new(kind);
    }
});
