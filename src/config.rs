//! Server configuration and modpack-customizable JSON loot tables for LootBags.
//!
//! Two server config files are registered under `mod_id = "lootbags"` (world
//! `serverconfig/` overrides global `config/` automatically):
//!
//! - `lootbags-server.toml`: mob drop chances and optional inline per-tier JSON overrides.
//! - `lootbags-tables.json`: dedicated JSON file for per-tier loot table overrides.
//!
//! Custom entries support soft item resolution: if an entry references an item ID
//! from a mod that is not installed (for example `sky_gadgets:slime_boots`), it is
//! skipped gracefully at roll time without crashing or producing air.

use std::sync::RwLock;

use crate::{BagTier, LootEntry, MobClass};

/// Config file name for TOML settings.
pub const SERVER_CONFIG_FILE: &str = "lootbags-server.toml";

/// Config file name for dedicated JSON loot table overrides.
pub const TABLES_CONFIG_FILE: &str = "lootbags-tables.json";

/// Default `config/lootbags-server.toml` written on first load.
pub const DEFAULT_CONFIG_TOML: &str = r#"# LootBags server configuration (MIT)
# World-specific overrides can be placed in <world>/serverconfig/lootbags-server.toml.

# Chance (0.0 to 1.0) for standard hostile mobs to drop a loot bag.
hostile_drop_chance = 0.08

# Chance (0.0 to 1.0) for strong hostile mobs (Nether, End, Raid, etc.) to drop a loot bag.
strong_hostile_drop_chance = 0.16

# When true, bosses (Ender Dragon, Wither, Warden, Elder Guardian) always drop a bag.
# When false, bosses use strong_hostile_drop_chance.
boss_guaranteed_drop = true

# Optional per-tier JSON loot table overrides (leave empty to use built-in defaults
# or configure them in config/lootbags-tables.json instead).
#
# Shorthand array format (replaces that tier's default entries):
#   rare_table_json = '[{"item":"minecraft:diamond","min":2,"max":6,"weight":16},{"item":"sky_gadgets:slime_boots","min":1,"max":1,"weight":6}]'
#
# Object format (supports optional rolls_min, rolls_max, and replace = false to append):
#   epic_table_json = '{"replace":false,"entries":[{"item":"sky_gadgets:slime_sling","min":1,"max":1,"weight":5}]}'
common_table_json = ""
uncommon_table_json = ""
rare_table_json = ""
epic_table_json = ""
legendary_table_json = ""
"#;

/// Default `config/lootbags-tables.json` written on first load.
///
/// An empty JSON object keeps all five built-in Rust default loot tables active.
pub const DEFAULT_TABLES_JSON: &str = "{\n}\n";

/// Maximum number of rolls allowed per bag (matches the Bag Opener 3x3 buffer).
pub const MAX_ROLLS_PER_BAG: u32 = 9;

/// Owned loot table entry supporting arbitrary `<namespace>:<id>` items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomLootEntry {
    pub item_id: String,
    pub min: u32,
    pub max: u32,
    pub weight: u32,
}

impl From<&LootEntry> for CustomLootEntry {
    fn from(entry: &LootEntry) -> Self {
        Self {
            item_id: entry.item_id.to_owned(),
            min: entry.min,
            max: entry.max,
            weight: entry.weight,
        }
    }
}

/// Effective loot table for a single bag tier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TierLootTable {
    pub rolls_min: u32,
    pub rolls_max: u32,
    pub entries: Vec<CustomLootEntry>,
}

impl TierLootTable {
    pub fn default_for(tier: BagTier) -> Self {
        let (rolls_min, rolls_max) = tier.roll_count_range();
        let entries = tier
            .loot_entries()
            .iter()
            .map(CustomLootEntry::from)
            .collect();
        Self {
            rolls_min,
            rolls_max,
            entries,
        }
    }

    pub fn roll_count_range(&self) -> (u32, u32) {
        let min = self.rolls_min.clamp(1, MAX_ROLLS_PER_BAG);
        let max = self.rolls_max.clamp(min, MAX_ROLLS_PER_BAG);
        (min, max)
    }
}

/// Drop chance configuration values from `lootbags-server.toml`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DropChanceConfig {
    pub hostile_drop_chance: f32,
    pub strong_hostile_drop_chance: f32,
    pub boss_guaranteed_drop: bool,
}

impl Default for DropChanceConfig {
    fn default() -> Self {
        Self {
            hostile_drop_chance: 0.08,
            strong_hostile_drop_chance: 0.16,
            boss_guaranteed_drop: true,
        }
    }
}

/// Merged runtime configuration for LootBags.
#[derive(Debug, Clone, PartialEq)]
pub struct LootBagsConfig {
    pub hostile_drop_chance: f32,
    pub strong_hostile_drop_chance: f32,
    pub boss_guaranteed_drop: bool,
    pub tables: [TierLootTable; 5],
}

impl Default for LootBagsConfig {
    fn default() -> Self {
        let drops = DropChanceConfig::default();
        Self {
            hostile_drop_chance: drops.hostile_drop_chance,
            strong_hostile_drop_chance: drops.strong_hostile_drop_chance,
            boss_guaranteed_drop: drops.boss_guaranteed_drop,
            tables: core::array::from_fn(|i| TierLootTable::default_for(BagTier::from_index(i as i32))),
        }
    }
}

impl LootBagsConfig {
    pub fn tier_table(&self, tier: BagTier) -> &TierLootTable {
        &self.tables[tier as usize]
    }

    /// Returns drop probability as `(numerator, denominator)` over `10_000`.
    pub fn drop_chance(&self, class: MobClass) -> (u32, u32) {
        let prob = match class {
            MobClass::Boss => {
                if self.boss_guaranteed_drop {
                    1.0
                } else {
                    self.strong_hostile_drop_chance
                }
            }
            MobClass::StrongHostile => self.strong_hostile_drop_chance,
            MobClass::StandardHostile => self.hostile_drop_chance,
        };
        let num = (prob.clamp(0.0, 1.0) * 10_000.0).round() as u32;
        (num, 10_000)
    }
}

/// Layered config state so `lootbags-server.toml` and `lootbags-tables.json`
/// can load or reload in any order without clobbering each other.
struct ConfigState {
    drops: DropChanceConfig,
    toml_overrides: [Option<TierLootTable>; 5],
    json_overrides: [Option<TierLootTable>; 5],
    merged: LootBagsConfig,
}

impl ConfigState {
    fn new() -> Self {
        Self {
            drops: DropChanceConfig::default(),
            toml_overrides: core::array::from_fn(|_| None),
            json_overrides: core::array::from_fn(|_| None),
            merged: LootBagsConfig::default(),
        }
    }

    fn rebuild(&mut self) {
        let tables = core::array::from_fn(|i| {
            let tier = BagTier::from_index(i as i32);
            self.toml_overrides[i]
                .clone()
                .or_else(|| self.json_overrides[i].clone())
                .unwrap_or_else(|| TierLootTable::default_for(tier))
        });
        self.merged = LootBagsConfig {
            hostile_drop_chance: self.drops.hostile_drop_chance,
            strong_hostile_drop_chance: self.drops.strong_hostile_drop_chance,
            boss_guaranteed_drop: self.drops.boss_guaranteed_drop,
            tables,
        };
    }
}

static LIVE_CONFIG: RwLock<Option<ConfigState>> = RwLock::new(None);

/// Applies `lootbags-server.toml` contents to the live configuration.
pub fn apply_server_toml(text: &str) {
    let (drops, overrides) = parse_server_toml(text);
    if let Ok(mut guard) = LIVE_CONFIG.write() {
        let state = guard.get_or_insert_with(ConfigState::new);
        state.drops = drops;
        state.toml_overrides = overrides;
        state.rebuild();
    }
}

/// Applies `lootbags-tables.json` contents to the live configuration.
pub fn apply_tables_json(text: &str) {
    let overrides = parse_tables_json(text);
    if let Ok(mut guard) = LIVE_CONFIG.write() {
        let state = guard.get_or_insert_with(ConfigState::new);
        state.json_overrides = overrides;
        state.rebuild();
    }
}

/// Resets a specific config file layer back to defaults (called on `config_unloading`).
pub fn unload_config_file(file: &str) {
    if let Ok(mut guard) = LIVE_CONFIG.write()
        && let Some(state) = guard.as_mut()
    {
        if file == SERVER_CONFIG_FILE {
            state.drops = DropChanceConfig::default();
            state.toml_overrides = core::array::from_fn(|_| None);
            state.rebuild();
        } else if file == TABLES_CONFIG_FILE {
            state.json_overrides = core::array::from_fn(|_| None);
            state.rebuild();
        }
    }
}

/// Returns a snapshot of the active merged configuration (defaults if none loaded yet).
pub fn current_config() -> LootBagsConfig {
    LIVE_CONFIG
        .read()
        .ok()
        .and_then(|g| g.as_ref().map(|s| s.merged.clone()))
        .unwrap_or_default()
}

/// Parses `lootbags-server.toml` defensively, clamping out-of-range numbers.
pub fn parse_server_toml(text: &str) -> (DropChanceConfig, [Option<TierLootTable>; 5]) {
    let mut drops = DropChanceConfig::default();
    let mut overrides: [Option<TierLootTable>; 5] = core::array::from_fn(|_| None);

    let chars: Vec<char> = text.chars().collect();
    let mut pos = 0usize;

    while pos < chars.len() {
        // Skip leading whitespace and blank lines.
        while pos < chars.len() && matches!(chars[pos], ' ' | '\t' | '\r' | '\n') {
            pos += 1;
        }
        if pos >= chars.len() {
            break;
        }
        // Skip comment lines.
        if chars[pos] == '#' {
            while pos < chars.len() && chars[pos] != '\n' {
                pos += 1;
            }
            continue;
        }

        // Read key up to '=' or newline.
        let key_start = pos;
        while pos < chars.len() && chars[pos] != '=' && chars[pos] != '\n' {
            pos += 1;
        }
        if pos >= chars.len() || chars[pos] != '=' {
            while pos < chars.len() && chars[pos] != '\n' {
                pos += 1;
            }
            continue;
        }
        let key: String = chars[key_start..pos].iter().collect();
        let key = key.trim();
        pos += 1; // skip '='

        while pos < chars.len() && matches!(chars[pos], ' ' | '\t') {
            pos += 1;
        }

        let value = parse_toml_value(&chars, &mut pos);

        match key {
            "hostile_drop_chance" => {
                if let Ok(x) = value.parse::<f32>()
                    && x.is_finite()
                {
                    drops.hostile_drop_chance = x.clamp(0.0, 1.0);
                }
            }
            "strong_hostile_drop_chance" => {
                if let Ok(x) = value.parse::<f32>()
                    && x.is_finite()
                {
                    drops.strong_hostile_drop_chance = x.clamp(0.0, 1.0);
                }
            }
            "boss_guaranteed_drop" => {
                if value.eq_ignore_ascii_case("true") {
                    drops.boss_guaranteed_drop = true;
                } else if value.eq_ignore_ascii_case("false") {
                    drops.boss_guaranteed_drop = false;
                }
            }
            "common_table_json" => {
                overrides[BagTier::Common as usize] = parse_tier_json(BagTier::Common, &value);
            }
            "uncommon_table_json" => {
                overrides[BagTier::Uncommon as usize] = parse_tier_json(BagTier::Uncommon, &value);
            }
            "rare_table_json" => {
                overrides[BagTier::Rare as usize] = parse_tier_json(BagTier::Rare, &value);
            }
            "epic_table_json" => {
                overrides[BagTier::Epic as usize] = parse_tier_json(BagTier::Epic, &value);
            }
            "legendary_table_json" => {
                overrides[BagTier::Legendary as usize] = parse_tier_json(BagTier::Legendary, &value);
            }
            _ => {}
        }
    }

    (drops, overrides)
}

/// Parses a single TOML value (bare value, `"..."`, `'...'`, `"""..."""`, or `'''...'''`).
fn parse_toml_value(chars: &[char], pos: &mut usize) -> String {
    if *pos >= chars.len() {
        return String::new();
    }

    // Triple-quoted multiline basic string """..."""
    if chars[*pos..].starts_with(&['"', '"', '"']) {
        *pos += 3;
        if *pos < chars.len() && chars[*pos] == '\n' {
            *pos += 1;
        } else if chars[*pos..].starts_with(&['\r', '\n']) {
            *pos += 2;
        }
        let mut out = String::new();
        while *pos < chars.len() && !chars[*pos..].starts_with(&['"', '"', '"']) {
            if chars[*pos] == '\\' && *pos + 1 < chars.len() {
                *pos += 1;
                out.push(unescape_toml_char(chars[*pos]));
            } else {
                out.push(chars[*pos]);
            }
            *pos += 1;
        }
        if chars[*pos..].starts_with(&['"', '"', '"']) {
            *pos += 3;
        }
        skip_to_eol(chars, pos);
        return out.trim().to_owned();
    }

    // Triple-quoted multiline literal string '''...'''
    if chars[*pos..].starts_with(&['\'', '\'', '\'']) {
        *pos += 3;
        if *pos < chars.len() && chars[*pos] == '\n' {
            *pos += 1;
        } else if chars[*pos..].starts_with(&['\r', '\n']) {
            *pos += 2;
        }
        let start = *pos;
        while *pos < chars.len() && !chars[*pos..].starts_with(&['\'', '\'', '\'']) {
            *pos += 1;
        }
        let out: String = chars[start..*pos].iter().collect();
        if chars[*pos..].starts_with(&['\'', '\'', '\'']) {
            *pos += 3;
        }
        skip_to_eol(chars, pos);
        return out.trim().to_owned();
    }

    // Single-line basic string "..."
    if chars[*pos] == '"' {
        *pos += 1;
        let mut out = String::new();
        while *pos < chars.len() && chars[*pos] != '"' && chars[*pos] != '\n' {
            if chars[*pos] == '\\' && *pos + 1 < chars.len() {
                *pos += 1;
                out.push(unescape_toml_char(chars[*pos]));
            } else {
                out.push(chars[*pos]);
            }
            *pos += 1;
        }
        if *pos < chars.len() && chars[*pos] == '"' {
            *pos += 1;
        }
        skip_to_eol(chars, pos);
        return out.trim().to_owned();
    }

    // Single-line literal string '...'
    if chars[*pos] == '\'' {
        *pos += 1;
        let start = *pos;
        while *pos < chars.len() && chars[*pos] != '\'' && chars[*pos] != '\n' {
            *pos += 1;
        }
        let out: String = chars[start..*pos].iter().collect();
        if *pos < chars.len() && chars[*pos] == '\'' {
            *pos += 1;
        }
        skip_to_eol(chars, pos);
        return out.trim().to_owned();
    }

    // Bare value (up to '#' comment or newline)
    let start = *pos;
    while *pos < chars.len() && chars[*pos] != '#' && chars[*pos] != '\n' {
        *pos += 1;
    }
    let out: String = chars[start..*pos].iter().collect();
    skip_to_eol(chars, pos);
    out.trim().to_owned()
}

fn unescape_toml_char(ch: char) -> char {
    match ch {
        'n' => '\n',
        'r' => '\r',
        't' => '\t',
        '\\' => '\\',
        '"' => '"',
        other => other,
    }
}

fn skip_to_eol(chars: &[char], pos: &mut usize) {
    while *pos < chars.len() && chars[*pos] != '\n' {
        *pos += 1;
    }
    if *pos < chars.len() && chars[*pos] == '\n' {
        *pos += 1;
    }
}

/// Parses a dedicated `lootbags-tables.json` object mapping tier names
/// (`"common"`, `"uncommon"`, `"rare"`, `"epic"`, `"legendary"`) to overrides.
pub fn parse_tables_json(text: &str) -> [Option<TierLootTable>; 5] {
    let mut overrides: [Option<TierLootTable>; 5] = core::array::from_fn(|_| None);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return overrides;
    }
    let Ok(JsonValue::Object(map)) = parse_json(trimmed) else {
        return overrides;
    };

    for (key, value) in map {
        if let Some(tier) = parse_tier_name(&key) {
            overrides[tier as usize] = parse_tier_value(tier, &value);
        }
    }
    overrides
}

/// Parses a single tier override from a JSON string.
/// Returns `None` if the string is blank, invalid JSON, or yields no valid entries.
pub fn parse_tier_json(tier: BagTier, json_text: &str) -> Option<TierLootTable> {
    let trimmed = json_text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let value = parse_json(trimmed).ok()?;
    parse_tier_value(tier, &value)
}

fn parse_tier_name(name: &str) -> Option<BagTier> {
    match name.trim().to_ascii_lowercase().as_str() {
        "common" | "common_bag" => Some(BagTier::Common),
        "uncommon" | "uncommon_bag" => Some(BagTier::Uncommon),
        "rare" | "rare_bag" => Some(BagTier::Rare),
        "epic" | "epic_bag" => Some(BagTier::Epic),
        "legendary" | "legendary_bag" => Some(BagTier::Legendary),
        _ => None,
    }
}

fn parse_tier_value(tier: BagTier, value: &JsonValue) -> Option<TierLootTable> {
    let default_table = TierLootTable::default_for(tier);
    match value {
        // Shorthand array: replaces default entries, keeps default rolls_min/rolls_max.
        JsonValue::Array(items) => {
            let entries = parse_entry_list(items);
            if entries.is_empty() {
                return None;
            }
            Some(TierLootTable {
                rolls_min: default_table.rolls_min,
                rolls_max: default_table.rolls_max,
                entries,
            })
        }
        // Object form: { "rolls_min"?, "rolls_max"?, "replace"?, "entries": [...] }
        JsonValue::Object(fields) => {
            let rolls_min = find_u32(fields, "rolls_min")
                .unwrap_or(default_table.rolls_min)
                .clamp(1, MAX_ROLLS_PER_BAG);
            let rolls_max = find_u32(fields, "rolls_max")
                .unwrap_or(default_table.rolls_max)
                .clamp(rolls_min, MAX_ROLLS_PER_BAG);
            let replace = find_bool(fields, "replace").unwrap_or(true);

            let custom_entries = match find_field(fields, "entries") {
                Some(JsonValue::Array(items)) => parse_entry_list(items),
                Some(_) => return None,
                None => Vec::new(),
            };

            let entries = if replace {
                if custom_entries.is_empty() {
                    // Allow overriding only rolls_min/rolls_max without wiping the table.
                    if find_field(fields, "entries").is_some() {
                        return None;
                    }
                    default_table.entries
                } else {
                    custom_entries
                }
            } else {
                let mut merged = default_table.entries;
                merged.extend(custom_entries);
                merged
            };

            Some(TierLootTable {
                rolls_min,
                rolls_max,
                entries,
            })
        }
        _ => None,
    }
}

fn parse_entry_list(items: &[JsonValue]) -> Vec<CustomLootEntry> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if let Some(entry) = parse_single_entry(item) {
            out.push(entry);
        }
    }
    out
}

fn parse_single_entry(value: &JsonValue) -> Option<CustomLootEntry> {
    let JsonValue::Object(fields) = value else {
        return None;
    };
    let raw_id = find_str(fields, "item").or_else(|| find_str(fields, "item_id"))?;
    let item_id = raw_id.trim();
    if !is_valid_namespaced_id(item_id) {
        return None;
    }

    let weight = find_u32(fields, "weight").unwrap_or(1);
    if weight == 0 {
        return None;
    }
    let min = find_u32(fields, "min").unwrap_or(1).clamp(1, 64);
    let max = find_u32(fields, "max").unwrap_or(min).clamp(min, 64);

    Some(CustomLootEntry {
        item_id: item_id.to_owned(),
        min,
        max,
        weight,
    })
}

fn is_valid_namespaced_id(id: &str) -> bool {
    let Some((ns, path)) = id.split_once(':') else {
        return false;
    };
    !ns.is_empty() && !path.is_empty() && !path.contains(':') && !id.chars().any(char::is_whitespace)
}

fn find_field<'a>(fields: &'a [(String, JsonValue)], key: &str) -> Option<&'a JsonValue> {
    fields.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn find_str<'a>(fields: &'a [(String, JsonValue)], key: &str) -> Option<&'a str> {
    match find_field(fields, key) {
        Some(JsonValue::String(s)) => Some(s.as_str()),
        _ => None,
    }
}

fn find_bool(fields: &[(String, JsonValue)], key: &str) -> Option<bool> {
    match find_field(fields, key) {
        Some(JsonValue::Bool(b)) => Some(*b),
        _ => None,
    }
}

fn find_u32(fields: &[(String, JsonValue)], key: &str) -> Option<u32> {
    match find_field(fields, key) {
        Some(JsonValue::Number(n)) if *n >= 0.0 && n.is_finite() => Some(n.floor() as u32),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Minimal zero-dependency JSON parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum JsonValue {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

fn parse_json(input: &str) -> Result<JsonValue, String> {
    let mut parser = JsonParser {
        bytes: input.as_bytes(),
        pos: 0,
    };
    parser.skip_ws();
    let value = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(format!("trailing characters at byte {}", parser.pos));
    }
    Ok(value)
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<JsonValue, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_object(),
            Some(b'[') => self.parse_array(),
            Some(b'"') => self.parse_string().map(JsonValue::String),
            Some(b't') => self.expect_literal(b"true", JsonValue::Bool(true)),
            Some(b'f') => self.expect_literal(b"false", JsonValue::Bool(false)),
            Some(b'n') => self.expect_literal(b"null", JsonValue::Null),
            Some(b'-') | Some(b'0'..=b'9') => self.parse_number(),
            Some(ch) => Err(format!("unexpected byte '{}' at {}", ch as char, self.pos)),
            None => Err("unexpected end of JSON input".to_owned()),
        }
    }

    fn expect_literal(&mut self, lit: &[u8], val: JsonValue) -> Result<JsonValue, String> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(format!("invalid literal at byte {}", self.pos))
        }
    }

    fn parse_object(&mut self) -> Result<JsonValue, String> {
        self.pos += 1; // '{'
        self.skip_ws();
        let mut entries = Vec::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(entries));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(format!("expected ':' at byte {}", self.pos));
            }
            self.pos += 1;
            let value = self.parse_value()?;
            entries.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(entries));
                }
                _ => return Err(format!("expected ',' or '}}' at byte {}", self.pos)),
            }
        }
    }

    fn parse_array(&mut self) -> Result<JsonValue, String> {
        self.pos += 1; // '['
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(format!("expected ',' or ']' at byte {}", self.pos)),
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err(format!("expected '\"' at byte {}", self.pos));
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = self.peek().ok_or_else(|| "unterminated escape".to_owned())?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        } else {
                            return Err(format!("invalid unicode scalar 0x{code:04x}"));
                        }
                    }
                    _ => return Err(format!("invalid escape '\\{}'", esc as char)),
                }
            } else if b < 0x80 {
                out.push(b as char);
                self.pos += 1;
            } else {
                // Multi-byte UTF-8 sequence.
                let rest = core::str::from_utf8(&self.bytes[self.pos..])
                    .map_err(|_| "invalid UTF-8 in JSON string".to_owned())?;
                let ch = rest.chars().next().ok_or_else(|| "unterminated string".to_owned())?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err("unterminated JSON string".to_owned())
    }

    fn parse_hex4(&mut self) -> Result<u32, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("truncated \\u escape".to_owned());
        }
        let s = core::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
            .map_err(|_| "invalid \\u escape".to_owned())?;
        self.pos += 4;
        u32::from_str_radix(s, 16).map_err(|_| format!("invalid hex escape '\\u{s}'"))
    }

    fn parse_number(&mut self) -> Result<JsonValue, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
        }
        let slice = core::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid number".to_owned())?;
        let n = slice
            .parse::<f64>()
            .map_err(|_| format!("invalid number '{slice}'"))?;
        Ok(JsonValue::Number(n))
    }
}
