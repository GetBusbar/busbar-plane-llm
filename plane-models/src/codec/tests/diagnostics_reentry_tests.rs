use super::warn_error_map_class_unrecognized;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

#[test]
fn an_error_map_warning_allows_synchronous_subscriber_reentry() {
    const VALUE: &str = "fixture_reentrant_unknown_error_map_class";
    let count = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&count);
    let hook: crate::sdk::log::TestHook = Arc::new(move |_| {
        counter.fetch_add(1, Ordering::Relaxed);
        warn_error_map_class_unrecognized(VALUE);
    });
    crate::sdk::log::with_test_hook(crate::sdk::log::LEVEL_DEBUG, hook, || {
        let mut map = foldhash::HashMap::default();
        map.insert("fixture".into(), VALUE.to_string());
        let mut raw = crate::sdk::upstream::RawUpstreamError::from_status(503);
        raw.provider_code = Some("fixture".to_string());
        let signal = crate::exchange::reply::failure::normalize(503, &raw, &map);
        assert_eq!(
            signal.class,
            busbar_plugin_sdk::upstream::StatusClass::ServerError
        );
    });
    assert_eq!(count.load(Ordering::Relaxed), 1);
}
