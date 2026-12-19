//! Third-party VST3, Audio Unit, and plugin-directory management commands.
//! Hosting itself lives in `soundcraft-vst3-host`, `soundcraft-clap-host`, and `soundcraft-au-host`;
//! id lookup for the mixer commands is shared in `cmd::clap::plugin_info`.
use super::{CommandSpec, always, bad, str_param};

use crate::cmd;
use serde_json::{Value, json};
use std::path::Path;

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            query "engine.vst3_plugins",
            "List VST3 Plugins",
            [],
            None,
            "{rescan?: bool} → [{id: \"vst3:<class id hex>\", class_id, name, vendor, version, sdk_version, sub_categories, category, is_instrument, path}]",
            always,
            |_, p| {
                let list = if p.get("rescan").and_then(Value::as_bool).unwrap_or(false) {
                    soundcraft_vst3_host::rescan()
                } else {
                    soundcraft_vst3_host::scan()
                };
                Ok(json!(list))
            }
        ),
        cmd!(
            query "engine.au_plugins",
            "List Audio Unit Plugins",
            [],
            None,
            "{rescan?: bool} → [{id: \"au:<type>:<subtype>:<manufacturer>\", name, vendor, version, component_type, subtype, manufacturer, category, is_instrument}]",
            always,
            |_, p| {
                let list = if p.get("rescan").and_then(Value::as_bool).unwrap_or(false) {
                    soundcraft_au_host::rescan()
                } else {
                    soundcraft_au_host::scan()
                };
                Ok(json!(list))
            }
        ),
        cmd!(
            query "engine.plugin_dirs",
            "Manage Custom Plugin Folders",
            [],
            None,
            "{add?: path, remove?: path} → {vst3_default, clap_default, custom, quarantined}",
            always,
            |_, p| {
                if let Some(add) = str_param(p, "add") {
                    let dir = Path::new(add);
                    if !soundcraft_vst3_host::scan::is_valid_dir(dir) {
                        return Err(bad("engine.plugin_dirs", format!("folder does not exist: `{add}`")));
                    }
                    soundcraft_vst3_host::add_search_dir(dir);
                    soundcraft_clap_host::add_search_dir(dir);
                }
                if let Some(rem) = str_param(p, "remove") {
                    let dir = Path::new(rem);
                    soundcraft_vst3_host::remove_search_dir(dir);
                    soundcraft_clap_host::remove_search_dir(dir);
                }
                let mut custom = soundcraft_vst3_host::extra_search_dirs();
                for d in soundcraft_clap_host::extra_search_dirs() {
                    if !custom.contains(&d) {
                        custom.push(d);
                    }
                }
                let mut quarantined: Vec<Value> = soundcraft_vst3_host::quarantined()
                    .into_iter()
                    .map(|(path, reason)| json!({"format": "vst3", "path": path, "reason": reason}))
                    .collect();
                quarantined.extend(
                    soundcraft_clap_host::quarantined()
                        .into_iter()
                        .map(|(path, reason)| json!({"format": "clap", "path": path, "reason": reason})),
                );
                Ok(json!({
                    "vst3_default": soundcraft_vst3_host::scan::default_search_paths(),
                    "clap_default": soundcraft_clap_host::scan::default_search_paths(),
                    "custom": custom,
                    "quarantined": quarantined,
                }))
            }
        ),
        cmd!(
            query "engine.rescan_plugins",
            "Rescan Third-Party Plugins",
            [],
            None,
            "{clear_quarantine?: bool} → {clap: n, vst3: n, au: n, quarantined: n}",
            always,
            |_, p| {
                if p.get("clear_quarantine").and_then(Value::as_bool).unwrap_or(false) {
                    soundcraft_vst3_host::clear_quarantine();
                    soundcraft_clap_host::clear_quarantine();
                }
                let clap = soundcraft_clap_host::rescan().len();
                let vst3 = soundcraft_vst3_host::rescan().len();
                let au = soundcraft_au_host::rescan().len();
                let quarantined = soundcraft_vst3_host::quarantined().len() + soundcraft_clap_host::quarantined().len();
                Ok(json!({"clap": clap, "vst3": vst3, "au": au, "quarantined": quarantined}))
            }
        ),
    ]
}

#[cfg(test)]
mod tests {
    use crate::Engine;
    use serde_json::json;

    #[test]
    fn vst3_plugins_query_returns_a_list() {
        let mut e = Engine::default();
        let v = e.execute("engine.vst3_plugins", &json!({})).unwrap();
        assert!(v.is_array());
    }

    #[test]
    fn au_and_plugin_dirs_queries_return_expected_shapes() {
        let mut e = Engine::default();
        assert!(e.execute("engine.au_plugins", &json!({})).unwrap().is_array());
        let dirs = e.execute("engine.plugin_dirs", &json!({})).unwrap();
        assert!(dirs["vst3_default"].is_array());
        assert!(dirs["clap_default"].is_array());
        assert!(dirs["custom"].is_array());
        assert!(dirs["quarantined"].is_array());
        assert!(e.execute("engine.plugin_dirs", &json!({"add": "/definitely/not/a/real/plugin/dir"})).is_err());
    }

    #[test]
    fn unknown_vst3_insert_is_an_error() {
        let mut e = Engine::default();
        e.execute("track.new", &json!({})).unwrap();
        let t = e.session().tracks[0].id.0;
        let id = "vst3:00000000000000000000000000000000";
        assert!(e.execute("mix.insert", &json!({"track": t, "plugin": id})).is_err());
        assert!(e.execute("mix.insert", &json!({"track": t, "plugin": "vst3:not-hex"})).is_err());
        assert!(crate::cmd::clap::plugin_info(id).is_none());
    }
}
