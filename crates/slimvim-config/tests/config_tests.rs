#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use slimvim_config::{
    ConfigCache, ConfigError, KeymapError, MemoryConfigCache, parse_config_auto, parse_config_json,
    parse_config_or_default, parse_config_toml, serialize_config_toml, validate_config,
    validate_key_sequence,
};
use slimvim_protocol::{ConfigFile, ThemeAppearance, ThemeError, builtin_colorscheme};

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
    assert_eq!(validate_key_sequence("<leader> f f"), Ok(()));
    assert_eq!(validate_key_sequence("<LocalLeader> h"), Ok(()));
    assert_eq!(
        validate_key_sequence("   "),
        Err(KeymapError::EmptySequence)
    );
    assert!(matches!(
        validate_key_sequence("<BadMod-a>"),
        Err(KeymapError::UnknownModifier(_))
    ));
}

#[test]
fn resolves_builtin_theme_preset_with_overrides_and_roundtrips_toml() {
    let toml_preset = r#"
[theme]
name = "tokyonight-night"
"#;
    let parsed = parse_config_toml(toml_preset).unwrap();
    let expected = builtin_colorscheme("tokyonight-night").unwrap();
    assert_eq!(parsed.theme, expected);

    // Explicit overrides merge on top of the preset instead of replacing it with slimvim-default.
    let toml_override = r##"
[theme]
name = "catppuccin-latte"
cursor = "#ff0000"
[theme.syntax]
keyword = "#00ff00"
"##;
    let overridden = parse_config_toml(toml_override).unwrap();
    let latte = builtin_colorscheme("catppuccin-latte").unwrap();
    assert_eq!(overridden.theme.appearance, ThemeAppearance::Light);
    assert_eq!(overridden.theme.background, latte.background);
    assert_eq!(overridden.theme.foreground, latte.foreground);
    assert_eq!(overridden.theme.cursor, "#ff0000");
    assert_eq!(
        overridden.theme.syntax.get("keyword").map(String::as_str),
        Some("#00ff00")
    );
    assert_eq!(
        overridden.theme.syntax.get("string"),
        latte.syntax.get("string")
    );

    // JSON config also resolves built-in theme presets.
    let json_preset = r#"{"theme":{"name":"gruvbox-dark"}}"#;
    let parsed_json = parse_config_json(json_preset).unwrap();
    assert_eq!(
        parsed_json.theme,
        builtin_colorscheme("gruvbox-dark").unwrap()
    );

    // `ThemeTokens::to_toml_string` parses directly as valid config TOML.
    let serialized_snippet = expected.to_toml_string();
    let reparsed_snippet = parse_config_toml(&serialized_snippet).unwrap();
    assert_eq!(reparsed_snippet.theme, expected);

    // Full `ConfigFile` TOML round-trip.
    let full_toml = serialize_config_toml(&overridden).unwrap();
    let roundtripped = parse_config_toml(&full_toml).unwrap();
    assert_eq!(roundtripped, overridden);
}
