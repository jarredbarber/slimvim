#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use slimvim_config::{
    ConfigCache, ConfigError, KeymapError, MemoryConfigCache, parse_config_auto, parse_config_json,
    parse_config_or_default, parse_config_toml, validate_config, validate_key_sequence,
};
use slimvim_protocol::{ConfigFile, ThemeAppearance, ThemeError};

#[test]
fn parses_toml_json_auto_validates_and_caches() {
    let toml_cfg = r##"
enabled_plugins = ["mode_vim"]
[theme]
background = "#fff"
foreground = "#11223380"
[theme.syntax]
keyword = "#f0a"
[[keymaps]]
mode = "normal"
sequence = "<Space> f f"
command = "picker.find_files"
"##;

    let parsed = parse_config_toml(toml_cfg).unwrap();
    assert_eq!(parsed.enabled_plugins, vec!["mode_vim"]);
    assert_eq!(parsed.theme.background, "#fff");
    assert_eq!(parsed.keymaps.len(), 1);
    assert_eq!(parse_config_auto(toml_cfg).unwrap(), parsed);

    let json_cfg = r##"{"theme":{"appearance":"light","cursor":"#1234"}}"##;
    let parsed_json = parse_config_json(json_cfg).unwrap();
    assert_eq!(parsed_json.theme.appearance, ThemeAppearance::Light);
    assert_eq!(parsed_json.theme.cursor, "#1234");
    assert_eq!(parse_config_auto(json_cfg).unwrap(), parsed_json);

    let (fallback, err) = parse_config_or_default("{ invalid");
    assert_eq!(fallback, ConfigFile::default());
    assert!(matches!(err, Some(ConfigError::Json(_))));

    let mut cache = MemoryConfigCache::new();
    assert_eq!(cache.load().unwrap(), None);
    cache.save(&parsed).unwrap();
    assert!(cache.raw_json().is_some());
    assert_eq!(cache.load().unwrap(), Some(parsed));
    cache.clear().unwrap();
    assert_eq!(cache.load().unwrap(), None);
}

#[test]
fn validates_versions_themes_and_keymaps() {
    assert!(matches!(
        parse_config_toml("version = 2"),
        Err(ConfigError::UnsupportedVersion(2))
    ));
    assert!(matches!(
        parse_config_toml("[theme]\nbackground = \"bad\""),
        Err(ConfigError::InvalidTheme(ThemeError::InvalidHexColor { .. }))
    ));
    assert!(matches!(
        parse_config_toml("[[keymaps]]\nmode = \"normal\"\nsequence = \"<C-BadKey>\"\ncommand = \"x\""),
        Err(ConfigError::InvalidKeymap {
            error: KeymapError::UnknownKey(_),
            ..
        })
    ));

    let mut cfg = ConfigFile::default();
    assert_eq!(validate_config(&cfg), Ok(()));
    cfg.keymaps.push(slimvim_protocol::KeymapBinding {
        mode: "   ".to_owned(),
        sequence: "jk".to_owned(),
        command: "escape".to_owned(),
        args: Vec::new(),
    });
    assert!(matches!(
        validate_config(&cfg),
        Err(ConfigError::InvalidStructure(_))
    ));

    assert_eq!(validate_key_sequence("<C-w> v"), Ok(()));
    assert_eq!(
        validate_key_sequence("   "),
        Err(KeymapError::EmptySequence)
    );
    assert!(matches!(
        validate_key_sequence("<BadMod-a>"),
        Err(KeymapError::UnknownModifier(_))
    ));
}
