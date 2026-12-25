//! The adapter on the host that runs the tests, which is no OpenWrt router.

use routerd_engine::Adapter;
use routerd_openwrt::{LocalHost, OpenWrtHost, OpenWrtReadOnlyAdapter, Tool};
use routerd_protocol::capabilities::Access;
use serde_json::json;

#[test]
fn another_system_offers_nothing() {
    if LocalHost.installed(Tool::Ubus) || LocalHost.installed(Tool::Uci) {
        eprintln!("this is an OpenWrt router");
        return;
    }
    let adapter = OpenWrtReadOnlyAdapter::local();
    let probe = adapter.probe();
    assert_eq!(probe.backend.os, "unknown");
    assert!(probe.resources.iter().all(|r| r.access == Access::None));
    let running = serde_json::to_value(adapter.observe().unwrap()).unwrap();
    for (id, section) in running.as_object().unwrap() {
        assert_eq!(*section, json!({"managed": false}), "{id}");
    }
    assert_eq!(running.as_object().unwrap().len(), 7);
}
