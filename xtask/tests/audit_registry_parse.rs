use xtask::audit_coverage_check::registry;

#[test]
fn registry_load_finds_known_actions() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../crates/shared/audit-log/src/action_type.rs");
    let reg = registry::load(&path).expect("parse");
    let login = reg.actions.get("auth.login").expect("auth.login");
    assert_eq!(login.kind, registry::Kind::Event);
    let pcu = reg
        .actions
        .get("plugin_config.update")
        .expect("plugin_config.update");
    assert_eq!(pcu.kind, registry::Kind::Stateful);
    let fill = reg
        .actions
        .get("host_software_item_plugin.config_fill")
        .expect("host_software_item_plugin.config_fill");
    assert_eq!(fill.kind, registry::Kind::Event);
    // Total should be 149 actions (148 + 1 new variant:
    // host_software_item_plugin.config_fill, the Software Discovery override-fill Event).
    assert_eq!(reg.actions.len(), 149);
}
