//! Original tiered LootBags mod (`MIT`, pure `horizon-mod-api`).
//!
//! Features:
//! - Five drawstring loot bag items: `common_bag`, `uncommon_bag`, `rare_bag`, `epic_bag`, `legendary_bag`.
//! - Right-click to open a bag for a tier-scaled bundle of vanilla items (overflow drops at player's feet).
//! - Hostile mob drop hook (`Hooks::living_drops`) with scaled chances and tier weights for standard, strong, and boss mobs.
//! - `bag_recycler` block: converts bags (GUI or hopper) into recycle points stored in NBT and crafts any chosen tier.
//! - `bag_opener` block: periodically opens inserted bags into a 3x3 buffer and auto-exports upward (`ITEMS` capability).

pub mod config;

use core::sync::atomic::{AtomicU64, Ordering};

use mod_api::{
    AnalogOutputEvent, Block, BlockEntityPart, BlockEntityTickEvent, BlockEntityTickPostEvent,
    BlockEntityTicksEvent, BlockPart, BlocksEvent, ClientHost, Config, ConfigKind,
    ConfigLoadingEvent, ConfigReloadingEvent, ConfigUnloadingEvent, Direction, Flow, Hand, Hooks,
    Host, HostSide, HostTransaction, ITEMS, Identifier, InteractionResult, Item, ItemDrop,
    ItemPart, ItemStack, ItemsEvent, LevelHost, LivingDropsEvent, MenuButtonEvent,
    MenuButtonValidEvent, MenuQuickMoveEvent, ModContainer, Rarity, RegisterConfigsEvent,
    Registrar, RegistrationContext, Screen, ScreenClickEvent, ScreenDrawEvent, ScreenEvent,
    ScreenTooltipEvent, ServerHost, SoundSource, Tag, Text, TooltipEvent, UseItemEvent,
    UseItemOnEvent, UseWithoutItemEvent, move_resources,
};

use crate::config::{
    CustomLootEntry, DEFAULT_CONFIG_TOML, DEFAULT_TABLES_JSON, LootBagsConfig,
    SERVER_CONFIG_FILE, TABLES_CONFIG_FILE, apply_server_toml, apply_tables_json, current_config,
    unload_config_file,
};

/// Monotonic entropy counter combined with entity/world state for deterministic variety.
static RNG_COUNTER: AtomicU64 = AtomicU64::new(0x9E37_79B9_7F4A_7C15);

/// Guards one-time lazy loading of `.horizon-mod-data/lootbags/*` outside `Phase::Config`.
static MOD_DATA_LOADED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn ensure_mod_data_loaded(host: &dyn Host) {
    if MOD_DATA_LOADED.swap(true, Ordering::Relaxed) {
        return;
    }
    let data = host.data_files();
    if let Ok(p) = mod_api::ConfigPath::new("server.toml")
        && let Ok(bytes) = data.read(&p)
        && let Ok(txt) = std::str::from_utf8(&bytes)
    {
        apply_server_toml(txt);
    }
    if let Ok(p) = mod_api::ConfigPath::new("tables.json")
        && let Ok(bytes) = data.read(&p)
        && let Ok(txt) = std::str::from_utf8(&bytes)
    {
        apply_tables_json(txt);
    }
}

/// Number of server ticks the Bag Opener waits per bag (1 second).
pub const OPENER_INTERVAL_TICKS: i32 = 20;

/// Maximum recycle points stored in a Bag Recycler.
pub const MAX_RECYCLE_POINTS: i32 = 1_000_000;

/// Menu button IDs for the Bag Recycler GUI.
pub const BTN_PREV_TIER: i32 = 1;
pub const BTN_NEXT_TIER: i32 = 2;
pub const BTN_CRAFT: i32 = 3;

/// Data slot indices for the Bag Recycler menu.
const REC_DATA_POINTS: usize = 0;
const REC_DATA_SELECTED: usize = 1;
const REC_DATA_LEN: usize = 2;

/// NBT keys for the Bag Recycler.
const NBT_POINTS: &str = "lb_points";
const NBT_SELECTED: &str = "lb_selected";

/// Data slot indices for the Bag Opener menu.
const OPN_DATA_TIMER: usize = 0;
const OPN_DATA_INTERVAL: usize = 1;
const OPN_DATA_LEN: usize = 2;

/// NBT key for the Bag Opener comparator readout.
const NBT_OPENER_FILL: &str = "lb_fill";

/// The 5 tiers of Loot Bags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BagTier {
    Common = 0,
    Uncommon = 1,
    Rare = 2,
    Epic = 3,
    Legendary = 4,
}

impl BagTier {
    pub const ALL: [BagTier; 5] = [
        BagTier::Common,
        BagTier::Uncommon,
        BagTier::Rare,
        BagTier::Epic,
        BagTier::Legendary,
    ];

    pub fn from_index(idx: i32) -> BagTier {
        match idx.clamp(0, 4) {
            0 => BagTier::Common,
            1 => BagTier::Uncommon,
            2 => BagTier::Rare,
            3 => BagTier::Epic,
            _ => BagTier::Legendary,
        }
    }

    pub fn from_item_id(id: &str) -> Option<BagTier> {
        let path = id.strip_prefix("lootbags:")?;
        match path {
            "common_bag" => Some(BagTier::Common),
            "uncommon_bag" => Some(BagTier::Uncommon),
            "rare_bag" => Some(BagTier::Rare),
            "epic_bag" => Some(BagTier::Epic),
            "legendary_bag" => Some(BagTier::Legendary),
            _ => None,
        }
    }

    pub const fn path(self) -> &'static str {
        match self {
            BagTier::Common => "common_bag",
            BagTier::Uncommon => "uncommon_bag",
            BagTier::Rare => "rare_bag",
            BagTier::Epic => "epic_bag",
            BagTier::Legendary => "legendary_bag",
        }
    }

    pub fn full_id(self) -> String {
        format!("lootbags:{}", self.path())
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            BagTier::Common => "Common Loot Bag",
            BagTier::Uncommon => "Uncommon Loot Bag",
            BagTier::Rare => "Rare Loot Bag",
            BagTier::Epic => "Epic Loot Bag",
            BagTier::Legendary => "Legendary Loot Bag",
        }
    }

    pub const fn short_name(self) -> &'static str {
        match self {
            BagTier::Common => "Common",
            BagTier::Uncommon => "Uncommon",
            BagTier::Rare => "Rare",
            BagTier::Epic => "Epic",
            BagTier::Legendary => "Legendary",
        }
    }

    pub const fn point_value(self) -> i32 {
        match self {
            BagTier::Common => 1,
            BagTier::Uncommon => 4,
            BagTier::Rare => 16,
            BagTier::Epic => 64,
            BagTier::Legendary => 256,
        }
    }

    pub const fn rarity(self) -> Rarity {
        match self {
            BagTier::Common => Rarity::Common,
            BagTier::Uncommon => Rarity::Uncommon,
            BagTier::Rare => Rarity::Rare,
            BagTier::Epic | BagTier::Legendary => Rarity::Epic,
        }
    }

    /// ARGB color used in tooltips and GUI labels.
    pub const fn color(self) -> u32 {
        match self {
            BagTier::Common => 0xFFD0_D4DC,
            BagTier::Uncommon => 0xFF55_FF55,
            BagTier::Rare => 0xFF55_AAFF,
            BagTier::Epic => 0xFFCC_66FF,
            BagTier::Legendary => 0xFFFF_AA22,
        }
    }

    /// Number of loot stacks rolled when opening a bag of this tier.
    pub const fn roll_count_range(self) -> (u32, u32) {
        match self {
            BagTier::Common => (2, 3),
            BagTier::Uncommon => (2, 3),
            BagTier::Rare => (3, 3),
            BagTier::Epic => (3, 4),
            BagTier::Legendary => (3, 4),
        }
    }

    pub fn loot_entries(self) -> &'static [LootEntry] {
        match self {
            BagTier::Common => COMMON_LOOT,
            BagTier::Uncommon => UNCOMMON_LOOT,
            BagTier::Rare => RARE_LOOT,
            BagTier::Epic => EPIC_LOOT,
            BagTier::Legendary => LEGENDARY_LOOT,
        }
    }

    pub fn prev(self) -> BagTier {
        let i = self as i32;
        BagTier::from_index((i + 4) % 5)
    }

    pub fn next(self) -> BagTier {
        let i = self as i32;
        BagTier::from_index((i + 1) % 5)
    }
}

/// A single weighted loot table entry for a bag tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LootEntry {
    pub item_id: &'static str,
    pub min: u32,
    pub max: u32,
    pub weight: u32,
}

pub const COMMON_LOOT: &[LootEntry] = &[
    LootEntry { item_id: "minecraft:cobblestone", min: 16, max: 48, weight: 20 },
    LootEntry { item_id: "minecraft:oak_log", min: 8, max: 24, weight: 16 },
    LootEntry { item_id: "minecraft:coal", min: 8, max: 20, weight: 15 },
    LootEntry { item_id: "minecraft:iron_ingot", min: 2, max: 6, weight: 10 },
    LootEntry { item_id: "minecraft:bread", min: 4, max: 12, weight: 14 },
    LootEntry { item_id: "minecraft:torch", min: 16, max: 32, weight: 14 },
    LootEntry { item_id: "minecraft:wheat_seeds", min: 6, max: 16, weight: 10 },
    LootEntry { item_id: "minecraft:dirt", min: 16, max: 32, weight: 12 },
    LootEntry { item_id: "minecraft:string", min: 4, max: 10, weight: 10 },
    LootEntry { item_id: "minecraft:bone", min: 4, max: 10, weight: 10 },
];

pub const UNCOMMON_LOOT: &[LootEntry] = &[
    LootEntry { item_id: "minecraft:iron_ingot", min: 6, max: 16, weight: 18 },
    LootEntry { item_id: "minecraft:gold_ingot", min: 4, max: 12, weight: 14 },
    LootEntry { item_id: "minecraft:redstone", min: 12, max: 32, weight: 15 },
    LootEntry { item_id: "minecraft:lapis_lazuli", min: 8, max: 24, weight: 13 },
    LootEntry { item_id: "minecraft:copper_ingot", min: 8, max: 24, weight: 14 },
    LootEntry { item_id: "minecraft:ender_pearl", min: 1, max: 3, weight: 8 },
    LootEntry { item_id: "minecraft:slime_ball", min: 2, max: 6, weight: 10 },
    LootEntry { item_id: "minecraft:glowstone_dust", min: 8, max: 16, weight: 12 },
    LootEntry { item_id: "minecraft:cooked_beef", min: 6, max: 14, weight: 12 },
    LootEntry { item_id: "minecraft:arrow", min: 16, max: 32, weight: 10 },
];

pub const RARE_LOOT: &[LootEntry] = &[
    LootEntry { item_id: "minecraft:diamond", min: 2, max: 6, weight: 16 },
    LootEntry { item_id: "minecraft:emerald", min: 4, max: 10, weight: 14 },
    LootEntry { item_id: "minecraft:blaze_rod", min: 2, max: 6, weight: 12 },
    LootEntry { item_id: "minecraft:quartz", min: 12, max: 28, weight: 14 },
    LootEntry { item_id: "minecraft:obsidian", min: 4, max: 12, weight: 12 },
    LootEntry { item_id: "minecraft:golden_apple", min: 1, max: 3, weight: 10 },
    LootEntry { item_id: "minecraft:ender_pearl", min: 3, max: 6, weight: 10 },
    LootEntry { item_id: "minecraft:ghast_tear", min: 1, max: 3, weight: 8 },
    LootEntry { item_id: "minecraft:prismarine_shard", min: 8, max: 16, weight: 10 },
    LootEntry { item_id: "minecraft:experience_bottle", min: 6, max: 14, weight: 10 },
];

pub const EPIC_LOOT: &[LootEntry] = &[
    LootEntry { item_id: "minecraft:diamond", min: 6, max: 16, weight: 16 },
    LootEntry { item_id: "minecraft:netherite_scrap", min: 1, max: 3, weight: 12 },
    LootEntry { item_id: "minecraft:wither_skeleton_skull", min: 1, max: 1, weight: 7 },
    LootEntry { item_id: "minecraft:shulker_shell", min: 1, max: 3, weight: 10 },
    LootEntry { item_id: "minecraft:ender_eye", min: 2, max: 5, weight: 12 },
    LootEntry { item_id: "minecraft:enchanted_golden_apple", min: 1, max: 1, weight: 6 },
    LootEntry { item_id: "minecraft:emerald", min: 8, max: 20, weight: 14 },
    LootEntry { item_id: "minecraft:blaze_rod", min: 4, max: 10, weight: 10 },
    LootEntry { item_id: "minecraft:ancient_debris", min: 1, max: 2, weight: 8 },
    LootEntry { item_id: "minecraft:totem_of_undying", min: 1, max: 1, weight: 6 },
];

pub const LEGENDARY_LOOT: &[LootEntry] = &[
    LootEntry { item_id: "minecraft:netherite_ingot", min: 1, max: 3, weight: 18 },
    LootEntry { item_id: "minecraft:nether_star", min: 1, max: 1, weight: 10 },
    LootEntry { item_id: "minecraft:elytra", min: 1, max: 1, weight: 8 },
    LootEntry { item_id: "minecraft:beacon", min: 1, max: 1, weight: 9 },
    LootEntry { item_id: "minecraft:totem_of_undying", min: 1, max: 2, weight: 12 },
    LootEntry { item_id: "minecraft:enchanted_golden_apple", min: 1, max: 3, weight: 14 },
    LootEntry { item_id: "minecraft:diamond_block", min: 2, max: 5, weight: 16 },
    LootEntry { item_id: "minecraft:emerald_block", min: 2, max: 5, weight: 14 },
    LootEntry { item_id: "minecraft:shulker_box", min: 1, max: 1, weight: 10 },
];

/// Fast, allocation-free SplitMix64 PRNG for deterministic loot rolls.
#[derive(Debug, Clone)]
pub struct Rng {
    state: u64,
}

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn range_u32(&mut self, min: u32, max: u32) -> u32 {
        if min >= max {
            return min;
        }
        let span = (max - min) as u64 + 1;
        min + (self.next_u64() % span) as u32
    }

    pub fn chance(&mut self, numerator: u32, denominator: u32) -> bool {
        if denominator == 0 || numerator == 0 {
            return false;
        }
        if numerator >= denominator {
            return true;
        }
        (self.next_u64() % denominator as u64) < numerator as u64
    }
}

fn next_seed(salt: u64) -> u64 {
    let seq = RNG_COUNTER.fetch_add(1, Ordering::Relaxed);
    seq.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ salt.rotate_left(17)
}

/// Rolls a bundle of `(item_id, count)` rewards from the built-in default table for `tier`.
pub fn roll_loot_bundle(tier: BagTier, rng: &mut Rng) -> Vec<(&'static str, u32)> {
    let entries = tier.loot_entries();
    let total_weight: u32 = entries.iter().map(|e| e.weight).sum();
    if total_weight == 0 {
        return Vec::new();
    }

    let (min_rolls, max_rolls) = tier.roll_count_range();
    let rolls = rng.range_u32(min_rolls, max_rolls);
    let mut results = Vec::with_capacity(rolls as usize);

    for _ in 0..rolls {
        let mut pick = (rng.next_u64() % total_weight as u64) as u32;
        let mut chosen = &entries[0];
        for entry in entries {
            if pick < entry.weight {
                chosen = entry;
                break;
            }
            pick -= entry.weight;
        }
        let count = rng.range_u32(chosen.min, chosen.max);
        results.push((chosen.item_id, count));
    }

    results
}

/// Rolls a bundle of `(item_id, count)` rewards using the active `LootBagsConfig`,
/// softly skipping any item IDs for which `item_exists` returns `false`.
///
/// If a custom tier table has zero resolvable items (e.g., all referenced mods are
/// uninstalled), it falls back to the resolvable built-in default entries so opening
/// a bag never crashes or yields air.
pub fn roll_loot_bundle_resolved<F>(
    tier: BagTier,
    cfg: &LootBagsConfig,
    rng: &mut Rng,
    mut item_exists: F,
) -> Vec<(String, u32)>
where
    F: FnMut(&str) -> bool,
{
    let table = cfg.tier_table(tier);
    let mut eligible: Vec<&CustomLootEntry> = table
        .entries
        .iter()
        .filter(|e| e.weight > 0 && item_exists(&e.item_id))
        .collect();

    let fallback_entries: Vec<CustomLootEntry>;
    if eligible.is_empty() {
        fallback_entries = tier
            .loot_entries()
            .iter()
            .map(CustomLootEntry::from)
            .filter(|e| e.weight > 0 && item_exists(&e.item_id))
            .collect();
        eligible = fallback_entries.iter().collect();
    }

    let total_weight: u32 = eligible.iter().map(|e| e.weight).sum();
    if total_weight == 0 {
        return Vec::new();
    }

    let (min_rolls, max_rolls) = table.roll_count_range();
    let rolls = rng.range_u32(min_rolls, max_rolls);
    let mut results = Vec::with_capacity(rolls as usize);

    for _ in 0..rolls {
        let mut pick = (rng.next_u64() % total_weight as u64) as u32;
        let mut chosen = eligible[0];
        for entry in &eligible {
            if pick < entry.weight {
                chosen = entry;
                break;
            }
            pick -= entry.weight;
        }
        let count = rng.range_u32(chosen.min, chosen.max);
        results.push((chosen.item_id.clone(), count));
    }

    results
}

/// Classification of hostile mobs for bag drops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MobClass {
    Boss,
    StrongHostile,
    StandardHostile,
}

impl MobClass {
    pub fn classify(entity_kind: &str) -> Option<MobClass> {
        let path = entity_kind
            .strip_prefix("minecraft:")
            .unwrap_or(entity_kind);
        match path {
            "ender_dragon" | "wither" | "warden" | "elder_guardian" => Some(MobClass::Boss),
            "wither_skeleton"
            | "blaze"
            | "ghast"
            | "enderman"
            | "piglin_brute"
            | "ravager"
            | "evoker"
            | "vindicator"
            | "shulker"
            | "hoglin"
            | "zoglin"
            | "piglin"
            | "witch"
            | "phantom"
            | "guardian"
            | "creeper" => Some(MobClass::StrongHostile),
            "zombie"
            | "husk"
            | "drowned"
            | "zombie_villager"
            | "skeleton"
            | "stray"
            | "bogged"
            | "spider"
            | "cave_spider"
            | "slime"
            | "magma_cube"
            | "pillager"
            | "silverfish"
            | "endermite"
            | "zombified_piglin"
            | "breeze"
            | "vex" => Some(MobClass::StandardHostile),
            _ => None,
        }
    }

    /// Drop probability as `(numerator, denominator)`.
    pub const fn drop_chance(self) -> (u32, u32) {
        match self {
            MobClass::Boss => (1, 1),            // 100%
            MobClass::StrongHostile => (16, 100), // 16%
            MobClass::StandardHostile => (8, 100), // 8%
        }
    }

    /// Rolls the dropped bag tier using a 0..100 weighted table.
    pub fn roll_tier(self, rng: &mut Rng) -> BagTier {
        let roll = (rng.next_u64() % 100) as u32;
        match self {
            MobClass::Boss => {
                if roll < 35 {
                    BagTier::Rare
                } else if roll < 75 {
                    BagTier::Epic
                } else {
                    BagTier::Legendary
                }
            }
            MobClass::StrongHostile => {
                if roll < 30 {
                    BagTier::Common
                } else if roll < 65 {
                    BagTier::Uncommon
                } else if roll < 87 {
                    BagTier::Rare
                } else if roll < 97 {
                    BagTier::Epic
                } else {
                    BagTier::Legendary
                }
            }
            MobClass::StandardHostile => {
                if roll < 55 {
                    BagTier::Common
                } else if roll < 83 {
                    BagTier::Uncommon
                } else if roll < 95 {
                    BagTier::Rare
                } else if roll < 99 {
                    BagTier::Epic
                } else {
                    BagTier::Legendary
                }
            }
        }
    }
}

/// Computes how many items of `bag_tier` can be recycled without exceeding `MAX_RECYCLE_POINTS`.
pub fn recycle_gain(current_points: i32, tier: BagTier, count: u32) -> (u32, i32) {
    let val = tier.point_value();
    let room = (MAX_RECYCLE_POINTS - current_points).max(0);
    let max_fit = (room / val) as u32;
    let consumed = count.min(max_fit);
    let next_points = current_points.saturating_add((consumed as i32).saturating_mul(val));
    (consumed, next_points.min(MAX_RECYCLE_POINTS))
}

/// Checks if a player can craft `target` with `current_points` and returns remaining points.
pub fn try_spend_points(current_points: i32, target: BagTier) -> Option<i32> {
    let cost = target.point_value();
    if current_points >= cost {
        Some(current_points - cost)
    } else {
        None
    }
}

fn ensure_len(data: &mut Vec<i32>, len: usize) {
    if data.len() < len {
        data.resize(len, 0);
    }
}

fn read_nbt_int(nbt: &mod_api::Compound, key: &str, default: i32) -> i32 {
    match nbt.get(&key.into()) {
        Some(Tag::Int(n)) => *n,
        _ => default,
    }
}

fn write_recycler_open_waila(nbt: &mut mod_api::Compound, points: i32, selected_idx: i32) {
    let tier = BagTier::from_index(selected_idx);
    let mut ow = mod_api::Compound::new();
    ow.insert(
        "lines".into(),
        Tag::List(vec![
            Tag::String(format!("Points: {points}").as_str().into()),
            Tag::String(
                format!("Target: {} ({} pts)", tier.short_name(), tier.point_value())
                    .as_str()
                    .into(),
            ),
        ]),
    );
    nbt.insert("open_waila".into(), Tag::Compound(ow));
}

fn write_opener_open_waila(nbt: &mut mod_api::Compound, fill: i32) {
    let mut ow = mod_api::Compound::new();
    let mut bar = mod_api::Compound::new();
    bar.insert("label".into(), Tag::String("Output Fill".into()));
    bar.insert("value".into(), Tag::Int(fill.clamp(0, 15)));
    bar.insert("max".into(), Tag::Int(15));
    bar.insert("color".into(), Tag::String("#FFB300".into()));
    ow.insert("bar".into(), Tag::Compound(bar));
    nbt.insert("open_waila".into(), Tag::Compound(ow));
}

fn stack_matches_item(host: &dyn Host, stack: &ItemStack, item_id: &str) -> bool {
    Identifier::parse(item_id)
        .ok()
        .and_then(|ident| host.item_key(&ident))
        .is_some_and(|key| key == stack.item())
}

fn bag_tier_of_stack(host: &dyn Host, stack: &ItemStack) -> Option<BagTier> {
    BagTier::ALL
        .into_iter()
        .find(|&tier| stack_matches_item(host, stack, &tier.full_id()))
}

fn item_exists(host: &dyn Host, item_id: &str) -> bool {
    Identifier::parse(item_id)
        .ok()
        .and_then(|ident| host.item_key(&ident))
        .is_some()
}

fn make_stack(host: &dyn Host, item_id: &str, count: u32) -> Option<ItemStack> {
    let ident = Identifier::parse(item_id).ok()?;
    let key = host.item_key(&ident)?;
    ItemStack::new(key, count)
}

/// Counts occupied output slots (slots 1..=9) for the Bag Opener comparator.
pub fn opener_fill_ratio(items: &[Option<ItemStack>]) -> i32 {
    if items.len() <= 1 {
        return 0;
    }
    let occupied = items[1..]
        .iter()
        .take(9)
        .filter(|s| s.as_ref().is_some_and(|st| st.count() > 0))
        .count() as i32;
    ((occupied * 15) / 9).clamp(0, 15)
}

/// Checks if the Bag Opener has enough room in slots 1..=9 to safely open another bag.
pub fn opener_has_room(items: &[Option<ItemStack>], needed_slots: usize) -> bool {
    let empty = (1..=9)
        .filter(|&i| items.get(i).and_then(Option::as_ref).is_none())
        .count();
    empty >= needed_slots
}

// ---------------------------------------------------------------------------
// Loot Bag ItemPart
// ---------------------------------------------------------------------------

pub struct LootBagItemPart {
    pub tier: BagTier,
}

#[mod_api::horizon_part]
impl ItemPart for LootBagItemPart {
    fn use_item(&self, host: HostSide<'_>, event: &mut UseItemEvent<'_>) -> Option<InteractionResult> {
        let HostSide::Server(host) = host else {
            return Some(InteractionResult::Success);
        };
        ensure_mod_data_loaded(host);
        let player = host.player(event.player)?;
        let creative = player.is_creative(host).unwrap_or(false);

        if !creative {
            let slot_idx = match event.hand {
                Hand::Main => player.selected_slot(host)? as u32,
                Hand::Off => 40,
            };
            let current_count = event.stack.count();
            if current_count <= 1 {
                let _ = player.set_inventory_slot(host, slot_idx, None);
            } else {
                let mut updated = event.stack.clone();
                let _ = updated.set_count(current_count - 1);
                let _ = player.set_inventory_slot(host, slot_idx, Some(updated));
            }
        }

        let seed = next_seed((event.player as u64) ^ (event.player_entity_id as u64) ^ (self.tier as u64));
        let mut rng = Rng::new(seed);
        let cfg = current_config();
        let rewards = roll_loot_bundle_resolved(self.tier, &cfg, &mut rng, |id| {
            item_exists(host, id)
        });

        let mut given_count = 0usize;
        for (item_id, count) in &rewards {
            if let Some(stack) = make_stack(host, item_id, *count) {
                let _ = player.give_stack(host, stack);
                given_count += 1;
            }
        }

        let pitch = 0.95 + (self.tier as u8 as f32 * 0.08);
        let _ = player.play_sound(
            host,
            "minecraft:entity.experience_orb.pickup",
            SoundSource::Players,
            0.7,
            pitch,
        );
        if matches!(self.tier, BagTier::Epic | BagTier::Legendary) {
            let _ = player.play_sound(
                host,
                "minecraft:entity.player.levelup",
                SoundSource::Players,
                0.6,
                1.0,
            );
        }

        let _ = player.action_bar(
            host,
            Text::literal(format!(
                "Opened {} (+{} stacks)",
                self.tier.display_name(),
                given_count
            )),
        );

        Some(InteractionResult::SuccessServer)
    }

    fn tooltip(&self, _host: &dyn ClientHost, event: &mut TooltipEvent<'_>) {
        event.lines.push((
            Text::literal(format!("Tier: {}", self.tier.short_name())),
            self.tier.color(),
        ));
        event.lines.push((
            Text::literal("Right-click to open"),
            0xFFAA_AAAA,
        ));
        event.lines.push((
            Text::literal(format!("Recycle value: {} pts", self.tier.point_value())),
            0xFF77_DD88,
        ));
    }
}

// ---------------------------------------------------------------------------
// Bag Recycler Block & BlockEntity
// ---------------------------------------------------------------------------

pub struct BagRecyclerPart;

#[mod_api::horizon_part]
impl BlockPart for BagRecyclerPart {
    fn analog_output(&self, level: &dyn LevelHost, event: &mut AnalogOutputEvent) {
        let pos = [event.pos.x, event.pos.y, event.pos.z];
        if let Some(nbt) = level.block_entity_data_at(pos) {
            let pts = read_nbt_int(&nbt, NBT_POINTS, 0).max(0);
            event.output = ((pts * 15) / 256).clamp(0, 15);
        }
    }

    fn use_without_item(
        &self,
        host: &mut dyn ServerHost,
        event: &mut UseWithoutItemEvent<'_>,
    ) -> Option<InteractionResult> {
        let player = host.player(event.click.player)?;
        let level = player.level(host)?;
        let be = host.block_entity(level, event.click.pos)?;
        let _ = player.open_menu(host, be);
        Some(InteractionResult::Consume)
    }

    fn use_item_on(
        &self,
        host: &mut dyn ServerHost,
        event: &mut UseItemOnEvent<'_>,
    ) -> Option<InteractionResult> {
        let player = host.player(event.click.player)?;
        let level = player.level(host)?;
        let be = host.block_entity(level, event.click.pos)?;
        let _ = player.open_menu(host, be);
        Some(InteractionResult::Consume)
    }
}

#[mod_api::horizon_part]
impl BlockEntityPart for BagRecyclerPart {
    fn block_entity_ticks(&self, _host: &dyn Host, event: &mut BlockEntityTicksEvent<'_>) {
        event.ticks = true;
    }

    fn block_entity_tick(&self, host: &mut dyn ServerHost, event: &mut BlockEntityTickEvent<'_>) {
        ensure_len(&mut event.entity.data, REC_DATA_LEN);
        if event.entity.items.len() < 2 {
            event.entity.items.resize(2, None);
        }

        let mut points = read_nbt_int(&event.entity.nbt, NBT_POINTS, 0).clamp(0, MAX_RECYCLE_POINTS);
        let selected = read_nbt_int(&event.entity.nbt, NBT_SELECTED, 1).clamp(0, 4);

        if let Some(input) = event.entity.items[0].take() {
            if let Some(tier) = bag_tier_of_stack(host, &input) {
                let (consumed, next_points) = recycle_gain(points, tier, input.count());
                points = next_points;
                let leftover = input.count().saturating_sub(consumed);
                if leftover > 0 {
                    let mut rest = input;
                    let _ = rest.set_count(leftover);
                    event.entity.items[0] = Some(rest);
                }
            } else {
                event.entity.items[0] = Some(input);
            }
        }

        let prev_points = read_nbt_int(&event.entity.nbt, NBT_POINTS, -1);
        let prev_selected = read_nbt_int(&event.entity.nbt, NBT_SELECTED, -1);
        event.entity.nbt.insert(NBT_POINTS.into(), Tag::Int(points));
        event.entity.nbt.insert(NBT_SELECTED.into(), Tag::Int(selected));
        if prev_points != points
            || prev_selected != selected
            || !event.entity.nbt.contains_key(&"open_waila".into())
        {
            write_recycler_open_waila(&mut event.entity.nbt, points, selected);
        }
        event.entity.data[REC_DATA_POINTS] = points;
        event.entity.data[REC_DATA_SELECTED] = selected;
    }

    fn screen(&self, _host: &dyn Host, _event: &mut ScreenEvent<'_>) -> Option<Screen> {
        Some(Screen {
            width: 176.0,
            height: 166.0,
            slots: vec![
                Some([26.0, 35.0]),  // input slot
                Some([134.0, 35.0]), // output slot
            ],
            inventory_x: 8.0,
            inventory_y: 84.0,
            own_labels: true,
            own_background: false,
            recipe_book: None,
            recipe_book_toggle: None,
        })
    }

    fn screen_draw(&self, _host: &dyn ClientHost, event: &mut ScreenDrawEvent<'_>) {
        let [ox, oy] = event.origin;
        let points = event.data.get(REC_DATA_POINTS).copied().unwrap_or(0);
        let target = BagTier::from_index(event.data.get(REC_DATA_SELECTED).copied().unwrap_or(1));
        let cost = target.point_value();
        let can_craft = points >= cost;

        event
            .draw
            .text("Bag Recycler", [ox + 8.0, oy + 6.0], 0xFF40_4040, false);
        event
            .draw
            .text("Inventory", [ox + 8.0, oy + 72.0], 0xFF40_4040, false);

        // Points readout panel
        event
            .draw
            .fill([ox + 46.0, oy + 18.0, 84.0, 14.0], 0xFF26_2A2E);
        event.draw.text(
            &format!("Pts: {points}"),
            [ox + 50.0, oy + 21.0],
            0xFF77_EE88,
            false,
        );

        // Tier selector row: <  Tier  > (center box widened to 58px for "Uncommon"/"Legendary")
        event
            .draw
            .fill([ox + 46.0, oy + 36.0, 12.0, 14.0], 0xFF3E_4650);
        event
            .draw
            .text("<", [ox + 49.0, oy + 39.0], 0xFFFF_FFFF, false);

        event
            .draw
            .fill([ox + 59.0, oy + 36.0, 58.0, 14.0], 0xFF20_2428);
        let label = target.short_name();
        let label_x = match target {
            BagTier::Common => 71.0,
            BagTier::Uncommon => 64.0,
            BagTier::Rare => 77.0,
            BagTier::Epic => 77.0,
            BagTier::Legendary => 62.0,
        };
        event
            .draw
            .text(label, [ox + label_x, oy + 39.0], target.color(), false);

        event
            .draw
            .fill([ox + 118.0, oy + 36.0, 12.0, 14.0], 0xFF3E_4650);
        event
            .draw
            .text(">", [ox + 121.0, oy + 39.0], 0xFFFF_FFFF, false);

        // Craft button
        let btn_bg = if can_craft { 0xFF2E_7D32 } else { 0xFF4E_4E4E };
        let btn_fg = if can_craft { 0xFFFF_FFFF } else { 0xFFAA_AAAA };
        event
            .draw
            .fill([ox + 46.0, oy + 54.0, 84.0, 14.0], btn_bg);
        event.draw.text(
            &format!("Craft ({cost})"),
            [ox + 58.0, oy + 57.0],
            btn_fg,
            false,
        );
    }

    fn screen_click(&self, _host: &dyn ClientHost, event: &mut ScreenClickEvent<'_>) -> Option<i32> {
        let [mx, my] = event.at;
        if (46.0..=58.0).contains(&mx) && (36.0..=50.0).contains(&my) {
            return Some(BTN_PREV_TIER);
        }
        if (118.0..=130.0).contains(&mx) && (36.0..=50.0).contains(&my) {
            return Some(BTN_NEXT_TIER);
        }
        if (46.0..=130.0).contains(&mx) && (54.0..=68.0).contains(&my) {
            return Some(BTN_CRAFT);
        }
        None
    }

    fn menu_button_valid(&self, _host: &mut dyn ServerHost, event: &mut MenuButtonValidEvent<'_>) -> Flow {
        match event.context.id {
            BTN_PREV_TIER | BTN_NEXT_TIER | BTN_CRAFT => Flow::Continue,
            _ => Flow::Cancel,
        }
    }

    fn menu_button(&self, host: &mut dyn ServerHost, mut event: &mut MenuButtonEvent<'_>) {
        if event.entity.items.len() < 2 {
            event.entity.items.resize(2, None);
        }
        let points = read_nbt_int(&event.entity.nbt, NBT_POINTS, 0).clamp(0, MAX_RECYCLE_POINTS);
        let selected = BagTier::from_index(read_nbt_int(&event.entity.nbt, NBT_SELECTED, 1));

        match event.context.id {
            BTN_PREV_TIER => {
                let next = selected.prev() as i32;
                event.entity.nbt.insert(NBT_SELECTED.into(), Tag::Int(next));
                write_recycler_open_waila(&mut event.entity.nbt, points, next);
                ensure_len(&mut event.entity.data, REC_DATA_LEN);
                event.entity.data[REC_DATA_SELECTED] = next;
            }
            BTN_NEXT_TIER => {
                let next = selected.next() as i32;
                event.entity.nbt.insert(NBT_SELECTED.into(), Tag::Int(next));
                write_recycler_open_waila(&mut event.entity.nbt, points, next);
                ensure_len(&mut event.entity.data, REC_DATA_LEN);
                event.entity.data[REC_DATA_SELECTED] = next;
            }
            BTN_CRAFT => {
                let Some(remaining) = try_spend_points(points, selected) else {
                    return;
                };
                let target_id = selected.full_id();
                let can_output = match &event.entity.items[1] {
                    None => true,
                    Some(existing) => {
                        stack_matches_item(host, existing, &target_id) && existing.count() < 64
                    }
                };
                if !can_output {
                    return;
                }
                if let Some(existing) = event.entity.items[1].as_mut() {
                    let _ = existing.set_count(existing.count() + 1);
                } else if let Some(stack) = make_stack(host, &target_id, 1) {
                    event.entity.items[1] = Some(stack);
                } else {
                    return;
                }
                event.entity.nbt.insert(NBT_POINTS.into(), Tag::Int(remaining));
                write_recycler_open_waila(&mut event.entity.nbt, remaining, selected as i32);
                ensure_len(&mut event.entity.data, REC_DATA_LEN);
                event.entity.data[REC_DATA_POINTS] = remaining;
            }
            _ => {}
        }
        let _ = &mut event;
    }

    fn screen_tooltip(&self, _host: &dyn ClientHost, event: &mut ScreenTooltipEvent<'_>) {
        let [mx, my] = event.at;
        let target = BagTier::from_index(event.data.get(REC_DATA_SELECTED).copied().unwrap_or(1));
        if (50.0..=126.0).contains(&mx) && (54.0..=68.0).contains(&my) {
            event.lines.push(format!("Craft 1x {}", target.display_name()));
            event.lines.push(format!("Cost: {} points", target.point_value()));
        } else if (50.0..=126.0).contains(&mx) && (18.0..=32.0).contains(&my) {
            event.lines.push("Insert any loot bag on the left".to_owned());
            event.lines.push("C=1  U=4  R=16  E=64  L=256".to_owned());
        }
    }

    fn menu_quick_move(&self, _host: &mut dyn ServerHost, _event: &mut MenuQuickMoveEvent<'_>) -> Flow {
        Flow::Continue
    }
}

// ---------------------------------------------------------------------------
// Bag Opener Block & BlockEntity
// ---------------------------------------------------------------------------

pub struct BagOpenerPart;

#[mod_api::horizon_part]
impl BlockPart for BagOpenerPart {
    fn analog_output(&self, level: &dyn LevelHost, event: &mut AnalogOutputEvent) {
        let pos = [event.pos.x, event.pos.y, event.pos.z];
        if let Some(nbt) = level.block_entity_data_at(pos) {
            event.output = read_nbt_int(&nbt, NBT_OPENER_FILL, 0).clamp(0, 15);
        }
    }

    fn use_without_item(
        &self,
        host: &mut dyn ServerHost,
        event: &mut UseWithoutItemEvent<'_>,
    ) -> Option<InteractionResult> {
        let player = host.player(event.click.player)?;
        let level = player.level(host)?;
        let be = host.block_entity(level, event.click.pos)?;
        let _ = player.open_menu(host, be);
        Some(InteractionResult::Consume)
    }

    fn use_item_on(
        &self,
        host: &mut dyn ServerHost,
        event: &mut UseItemOnEvent<'_>,
    ) -> Option<InteractionResult> {
        let player = host.player(event.click.player)?;
        let level = player.level(host)?;
        let be = host.block_entity(level, event.click.pos)?;
        let _ = player.open_menu(host, be);
        Some(InteractionResult::Consume)
    }
}

#[mod_api::horizon_part]
impl BlockEntityPart for BagOpenerPart {
    fn block_entity_ticks(&self, _host: &dyn Host, event: &mut BlockEntityTicksEvent<'_>) {
        event.ticks = true;
    }

    fn block_entity_tick(&self, host: &mut dyn ServerHost, event: &mut BlockEntityTickEvent<'_>) {
        ensure_len(&mut event.entity.data, OPN_DATA_LEN);
        if event.entity.items.len() < 10 {
            event.entity.items.resize(10, None);
        }
        event.entity.data[OPN_DATA_INTERVAL] = OPENER_INTERVAL_TICKS;

        let input_tier = event.entity.items[0]
            .as_ref()
            .and_then(|st| bag_tier_of_stack(host, st));

        let Some(tier) = input_tier else {
            event.entity.data[OPN_DATA_TIMER] = 0;
            let fill = opener_fill_ratio(&event.entity.items);
            let prev = read_nbt_int(&event.entity.nbt, NBT_OPENER_FILL, -1);
            event.entity.nbt.insert(NBT_OPENER_FILL.into(), Tag::Int(fill));
            if prev != fill || !event.entity.nbt.contains_key(&"open_waila".into()) {
                write_opener_open_waila(&mut event.entity.nbt, fill);
            }
            return;
        };

        let cfg = current_config();
        let max_rolls = cfg.tier_table(tier).roll_count_range().1 as usize;
        if !opener_has_room(&event.entity.items, max_rolls) {
            event.entity.data[OPN_DATA_TIMER] = 0;
            let fill = opener_fill_ratio(&event.entity.items);
            let prev = read_nbt_int(&event.entity.nbt, NBT_OPENER_FILL, -1);
            event.entity.nbt.insert(NBT_OPENER_FILL.into(), Tag::Int(fill));
            if prev != fill || !event.entity.nbt.contains_key(&"open_waila".into()) {
                write_opener_open_waila(&mut event.entity.nbt, fill);
            }
            return;
        }

        let next_t = event.entity.data[OPN_DATA_TIMER].saturating_add(1);
        if next_t >= OPENER_INTERVAL_TICKS {
            event.entity.data[OPN_DATA_TIMER] = 0;

            // Consume 1 bag from slot 0.
            if let Some(mut bag) = event.entity.items[0].take()
                && bag.count() > 1
            {
                let _ = bag.set_count(bag.count() - 1);
                event.entity.items[0] = Some(bag);
            }

            let pos_salt = (event.pos[0] as u64)
                ^ ((event.pos[1] as u64) << 21)
                ^ ((event.pos[2] as u64) << 42);
            let mut rng = Rng::new(next_seed(pos_salt));
            let rewards = roll_loot_bundle_resolved(tier, &cfg, &mut rng, |id| {
                item_exists(host, id)
            });

            for (item_id, mut count) in rewards {
                // First merge into matching stacks in output slots 1..=9.
                for slot in &mut event.entity.items[1..10] {
                    if count == 0 {
                        break;
                    }
                    if let Some(existing) = slot.as_mut()
                        && stack_matches_item(host, existing, &item_id)
                        && existing.count() < 64
                    {
                        let add = count.min(64 - existing.count());
                        let _ = existing.set_count(existing.count() + add);
                        count -= add;
                    }
                }
                // Then fill empty slots in 1..=9.
                for slot in &mut event.entity.items[1..10] {
                    if count == 0 {
                        break;
                    }
                    if slot.is_none()
                        && let Some(stack) = make_stack(host, &item_id, count.min(64))
                    {
                        count -= stack.count();
                        *slot = Some(stack);
                    }
                }
            }
        } else {
            event.entity.data[OPN_DATA_TIMER] = next_t;
        }

        let fill = opener_fill_ratio(&event.entity.items);
        let prev = read_nbt_int(&event.entity.nbt, NBT_OPENER_FILL, -1);
        event.entity.nbt.insert(NBT_OPENER_FILL.into(), Tag::Int(fill));
        if prev != fill || !event.entity.nbt.contains_key(&"open_waila".into()) {
            write_opener_open_waila(&mut event.entity.nbt, fill);
        }
    }

    fn block_entity_tick_post(
        &self,
        host: &mut dyn ServerHost,
        event: &mut BlockEntityTickPostEvent<'_>,
    ) {
        let Some(pos) = event.entity.position(host) else {
            return;
        };
        let Some(level) = event.entity.level(host) else {
            return;
        };
        let above = [pos[0], pos[1] + 1, pos[2]];
        let from = level.capability(host, &ITEMS, pos, Some(Direction::Up));
        let to = level.capability(host, &ITEMS, above, Some(Direction::Down));
        if let (Some(from_cap), Some(to_cap)) = (from, to) {
            let _ = host.transaction(|host, tx| {
                move_resources(host, &from_cap, &to_cap, |_| true, 64, tx)
            });
        }
    }

    fn screen(&self, _host: &dyn Host, _event: &mut ScreenEvent<'_>) -> Option<Screen> {
        let mut slots = Vec::with_capacity(10);
        // Input slot
        slots.push(Some([26.0, 35.0]));
        // 3x3 output grid
        for row in 0..3 {
            for col in 0..3 {
                slots.push(Some([98.0 + col as f32 * 18.0, 17.0 + row as f32 * 18.0]));
            }
        }
        Some(Screen {
            width: 176.0,
            height: 166.0,
            slots,
            inventory_x: 8.0,
            inventory_y: 84.0,
            own_labels: true,
            own_background: false,
            recipe_book: None,
            recipe_book_toggle: None,
        })
    }

    fn screen_draw(&self, _host: &dyn ClientHost, event: &mut ScreenDrawEvent<'_>) {
        let [ox, oy] = event.origin;
        let timer = event.data.get(OPN_DATA_TIMER).copied().unwrap_or(0).max(0);
        let interval = event
            .data
            .get(OPN_DATA_INTERVAL)
            .copied()
            .unwrap_or(OPENER_INTERVAL_TICKS)
            .max(1);
        let frac = (timer as f32 / interval as f32).clamp(0.0, 1.0);

        event
            .draw
            .text("Bag Opener", [ox + 8.0, oy + 6.0], 0xFF40_4040, false);
        event
            .draw
            .text("Inventory", [ox + 8.0, oy + 72.0], 0xFF40_4040, false);

        // Progress bar between input slot and 3x3 output grid
        event
            .draw
            .fill([ox + 54.0, oy + 40.0, 34.0, 6.0], 0xFF37_3737);
        event
            .draw
            .fill([ox + 55.0, oy + 41.0, 32.0, 4.0], 0xFF1E_1E1E);
        let pw = (32.0 * frac).round();
        if pw > 0.0 {
            event
                .draw
                .fill([ox + 55.0, oy + 41.0, pw, 4.0], 0xFF42_B2E0);
        }
    }

    fn screen_tooltip(&self, _host: &dyn ClientHost, event: &mut ScreenTooltipEvent<'_>) {
        let [mx, my] = event.at;
        if (54.0..=88.0).contains(&mx) && (38.0..=48.0).contains(&my) {
            event.lines.push("Opens 1 bag per second".to_owned());
            event.lines.push("Auto-exports upward".to_owned());
        }
    }

    fn menu_quick_move(&self, _host: &mut dyn ServerHost, _event: &mut MenuQuickMoveEvent<'_>) -> Flow {
        Flow::Continue
    }
}

// ---------------------------------------------------------------------------
// Mod Registration & Mob Drop Hook
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct LootBagsMod;

#[mod_api::horizon_mod]
impl Hooks for LootBagsMod {
    fn register(&self, r: &mut dyn Registrar, _cx: &RegistrationContext) {
        // Attach item behavior & tooltips to all 5 bag tiers.
        for tier in BagTier::ALL {
            let key = r.item_key(&tier.full_id());
            r.item_part(key, LootBagItemPart { tier });
        }

        // Bag Recycler block entity + hopper container.
        let rec_be = r
            .block_entity_type("bag_recycler")
            .blocks(&["lootbags:bag_recycler"])
            .build();
        let _ = r.block_entity_part(&rec_be, BagRecyclerPart);
        let rec_key = r.block_key("lootbags:bag_recycler");
        r.block_container(
            &rec_key,
            ModContainer {
                slots: 2,
                faces: core::array::from_fn(|dir| {
                    if dir == Direction::Down as usize {
                        vec![1]
                    } else {
                        vec![0]
                    }
                }),
                inputs: vec![0],
                outputs: vec![1],
                menu: Some("lootbags:bag_recycler".to_owned()),
            },
        );

        // Bag Opener block entity + hopper container (auto-exports upward).
        let opn_be = r
            .block_entity_type("bag_opener")
            .blocks(&["lootbags:bag_opener"])
            .build();
        let _ = r.block_entity_part(&opn_be, BagOpenerPart);
        let opn_key = r.block_key("lootbags:bag_opener");
        r.block_container(
            &opn_key,
            ModContainer {
                slots: 10,
                faces: core::array::from_fn(|dir| {
                    if dir == Direction::Up as usize {
                        (1..=9).collect()
                    } else {
                        vec![0]
                    }
                }),
                inputs: vec![0],
                outputs: (1..=9).collect(),
                menu: Some("lootbags:bag_opener".to_owned()),
            },
        );
    }

    fn items(&self, _cx: &RegistrationContext, event: &mut ItemsEvent<'_>) {
        for tier in BagTier::ALL {
            let mut item = Item::new(tier.full_id(), "minecraft:paper");
            item.max_stack_size = Some(64);
            item.rarity = Some(tier.rarity());
            event.items.push(item);
        }
    }

    fn blocks(&self, _cx: &RegistrationContext, event: &mut BlocksEvent<'_>) {
        for path in ["bag_recycler", "bag_opener"] {
            let mut block = Block::new(format!("lootbags:{path}"), "minecraft:iron_block");
            block.properties.hardness = Some(3.0);
            block.properties.explosion_resistance = Some(6.0);
            event.blocks.push(block);
        }
    }

    fn register_configs(&self, _host: HostSide, event: &mut RegisterConfigsEvent<'_>) {
        event.configs.push(Config::new(
            "lootbags",
            ConfigKind::Server,
            DEFAULT_CONFIG_TOML,
        ));
        event.configs.push(
            Config::new("lootbags", ConfigKind::Server, DEFAULT_TABLES_JSON)
                .file(TABLES_CONFIG_FILE),
        );
    }

    fn config_loading(&self, _host: HostSide, event: &mut ConfigLoadingEvent<'_>) {
        if event.config.mod_id != "lootbags" {
            return;
        }
        // NOTE: Horizon 26.4.1 forbids calling `data_files()` inside Phase::Config.
        // Apply the config text here; `.horizon-mod-data/lootbags/*` fallback overrides
        // are loaded safely once via `ensure_mod_data_loaded` outside Phase::Config.
        if event.config.file == SERVER_CONFIG_FILE {
            apply_server_toml(&event.config.text);
        } else if event.config.file == TABLES_CONFIG_FILE {
            apply_tables_json(&event.config.text);
        }
    }

    fn config_reloading(&self, _host: HostSide, event: &mut ConfigReloadingEvent<'_>) {
        if event.config.mod_id != "lootbags" {
            return;
        }
        if event.config.file == SERVER_CONFIG_FILE {
            apply_server_toml(&event.config.text);
        } else if event.config.file == TABLES_CONFIG_FILE {
            apply_tables_json(&event.config.text);
        }
    }

    fn config_unloading(&self, _host: &mut dyn ServerHost, event: &mut ConfigUnloadingEvent<'_>) {
        if event.config.mod_id == "lootbags" {
            unload_config_file(&event.config.file);
        }
    }

    fn living_drops(&self, host: &mut dyn ServerHost, event: &mut LivingDropsEvent<'_>) -> Flow {
        ensure_mod_data_loaded(host);
        // Never modify player death drops.
        if event.player.is_some() || event.cancelled {
            return Flow::Continue;
        }
        let Some(class) = MobClass::classify(event.kind) else {
            return Flow::Continue;
        };

        let mut rng = Rng::new(next_seed(event.entity as u64));
        let cfg = current_config();
        let (num, den) = cfg.drop_chance(class);
        if !rng.chance(num, den) {
            return Flow::Continue;
        }

        let tier = class.roll_tier(&mut rng);
        let Some(stack) = make_stack(host, &tier.full_id(), 1) else {
            return Flow::Continue;
        };
        let pos = event
            .drops
            .first()
            .map(|d| d.position)
            .unwrap_or([0.0, 0.0, 0.0]);
        if event.drops.is_empty() {
            return Flow::Continue;
        }
        event.drops.push(ItemDrop::new(stack, pos, [0.0, 0.2, 0.0], 10));
        Flow::Continue
    }
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bag_tiers_round_trip_and_values_scale() {
        let mut prev_value = 0;
        for (i, tier) in BagTier::ALL.iter().enumerate() {
            assert_eq!(BagTier::from_index(i as i32), *tier);
            assert_eq!(BagTier::from_item_id(&tier.full_id()), Some(*tier));
            assert!(tier.point_value() > prev_value);
            prev_value = tier.point_value();
        }
        assert_eq!(BagTier::from_item_id("minecraft:diamond"), None);
        assert_eq!(BagTier::Common.prev(), BagTier::Legendary);
        assert_eq!(BagTier::Legendary.next(), BagTier::Common);
    }

    #[test]
    fn loot_rolling_respects_bounds_and_valid_ids() {
        for tier in BagTier::ALL {
            let mut rng = Rng::new(12345 + tier as u64);
            let (min_rolls, max_rolls) = tier.roll_count_range();
            for _ in 0..100 {
                let bundle = roll_loot_bundle(tier, &mut rng);
                assert!(bundle.len() as u32 >= min_rolls);
                assert!(bundle.len() as u32 <= max_rolls);
                for (id, count) in bundle {
                    assert!(id.starts_with("minecraft:"), "unexpected id: {id}");
                    let entry = tier
                        .loot_entries()
                        .iter()
                        .find(|e| e.item_id == id)
                        .expect("rolled item must exist in tier table");
                    assert!(count >= entry.min && count <= entry.max);
                }
            }
        }
    }

    #[test]
    fn mob_classification_and_boss_tier_distribution() {
        assert_eq!(MobClass::classify("minecraft:ender_dragon"), Some(MobClass::Boss));
        assert_eq!(MobClass::classify("minecraft:wither"), Some(MobClass::Boss));
        assert_eq!(MobClass::classify("minecraft:blaze"), Some(MobClass::StrongHostile));
        assert_eq!(MobClass::classify("minecraft:zombie"), Some(MobClass::StandardHostile));
        assert_eq!(MobClass::classify("minecraft:cow"), None);
        assert_eq!(MobClass::classify("minecraft:villager"), None);

        let mut rng = Rng::new(42);
        let mut saw_legendary = false;
        for _ in 0..200 {
            let tier = MobClass::Boss.roll_tier(&mut rng);
            assert!(matches!(tier, BagTier::Rare | BagTier::Epic | BagTier::Legendary));
            if tier == BagTier::Legendary {
                saw_legendary = true;
            }
        }
        assert!(saw_legendary, "boss should occasionally roll Legendary");
    }

    #[test]
    fn recycle_math_and_overflow_protection() {
        assert_eq!(recycle_gain(0, BagTier::Common, 10), (10, 10));
        assert_eq!(recycle_gain(10, BagTier::Rare, 2), (2, 42));
        assert_eq!(recycle_gain(MAX_RECYCLE_POINTS - 5, BagTier::Uncommon, 5), (1, MAX_RECYCLE_POINTS - 1));
        assert_eq!(recycle_gain(MAX_RECYCLE_POINTS, BagTier::Legendary, 1), (0, MAX_RECYCLE_POINTS));

        assert_eq!(try_spend_points(3, BagTier::Uncommon), None);
        assert_eq!(try_spend_points(4, BagTier::Uncommon), Some(0));
        assert_eq!(try_spend_points(300, BagTier::Legendary), Some(44));
    }

    #[test]
    fn opener_room_and_fill_ratio() {
        let empty: Vec<Option<ItemStack>> = vec![None; 10];
        assert_eq!(opener_fill_ratio(&empty), 0);
        assert!(opener_has_room(&empty, 4));
        assert!(opener_has_room(&empty, 9));
        assert!(!opener_has_room(&empty, 10));
    }

    #[test]
    fn config_toml_parses_drop_chances_and_inline_json() {
        let toml = r#"
hostile_drop_chance = 0.25
strong_hostile_drop_chance = 0.50
boss_guaranteed_drop = false
rare_table_json = '[{"item":"sky_gadgets:slime_boots","min":1,"max":1,"weight":10},{"item":"minecraft:diamond","min":2,"max":4,"weight":20}]'
epic_table_json = """
{"rolls_min": 2, "rolls_max": 5, "replace": false, "entries": [{"item": "sky_gadgets:slime_sling", "min": 1, "max": 1, "weight": 8}]}
"""
"#;
        let (drops, overrides) = config::parse_server_toml(toml);
        assert!((drops.hostile_drop_chance - 0.25).abs() < 1e-6);
        assert!((drops.strong_hostile_drop_chance - 0.50).abs() < 1e-6);
        assert!(!drops.boss_guaranteed_drop);

        let rare = overrides[BagTier::Rare as usize]
            .as_ref()
            .expect("rare override should parse");
        assert_eq!(rare.entries.len(), 2);
        assert_eq!(rare.entries[0].item_id, "sky_gadgets:slime_boots");
        assert_eq!(rare.roll_count_range(), BagTier::Rare.roll_count_range());

        let epic = overrides[BagTier::Epic as usize]
            .as_ref()
            .expect("epic override should parse");
        assert_eq!(epic.roll_count_range(), (2, 5));
        assert_eq!(epic.entries.len(), EPIC_LOOT.len() + 1);
        assert_eq!(
            epic.entries.last().map(|e| e.item_id.as_str()),
            Some("sky_gadgets:slime_sling")
        );
    }

    #[test]
    fn config_tables_json_supports_merge_and_ignores_invalid() {
        let json = r#"{
            "legendary": {
                "replace": false,
                "rolls_min": 4,
                "rolls_max": 6,
                "entries": [
                    { "item": "sky_gadgets:angel_ring", "min": 1, "max": 1, "weight": 5 },
                    { "item": "bad_id_no_namespace", "min": 1, "max": 1, "weight": 5 },
                    { "item": "minecraft:stick", "min": 1, "max": 1, "weight": 0 }
                ]
            },
            "common": [
                { "item": "minecraft:apple", "min": 2, "max": 5, "weight": 10 }
            ]
        }"#;
        let overrides = config::parse_tables_json(json);

        let legendary = overrides[BagTier::Legendary as usize]
            .as_ref()
            .expect("legendary override should parse");
        assert_eq!(legendary.roll_count_range(), (4, 6));
        assert_eq!(legendary.entries.len(), LEGENDARY_LOOT.len() + 1);
        assert_eq!(
            legendary.entries.last().map(|e| e.item_id.as_str()),
            Some("sky_gadgets:angel_ring")
        );

        let common = overrides[BagTier::Common as usize]
            .as_ref()
            .expect("common override should parse");
        assert_eq!(common.entries.len(), 1);
        assert_eq!(common.entries[0].item_id, "minecraft:apple");
        assert_eq!(common.entries[0].min, 2);
        assert_eq!(common.entries[0].max, 5);

        assert!(config::parse_tier_json(BagTier::Rare, "{not valid json").is_none());
        assert!(config::parse_tier_json(BagTier::Rare, "[]").is_none());
        assert!(config::parse_tier_json(BagTier::Rare, "").is_none());
    }

    #[test]
    fn soft_item_resolution_skips_missing_mod_items_and_falls_back() {
        let mut cfg = LootBagsConfig::default();
        cfg.tables[BagTier::Rare as usize] = config::TierLootTable {
            rolls_min: 2,
            rolls_max: 2,
            entries: vec![
                CustomLootEntry {
                    item_id: "sky_gadgets:slime_boots".to_owned(),
                    min: 1,
                    max: 1,
                    weight: 100,
                },
                CustomLootEntry {
                    item_id: "minecraft:diamond".to_owned(),
                    min: 2,
                    max: 3,
                    weight: 1,
                },
            ],
        };

        // When sky_gadgets is not installed, only minecraft:diamond should roll.
        let mut rng = Rng::new(77);
        for _ in 0..25 {
            let bundle = roll_loot_bundle_resolved(BagTier::Rare, &cfg, &mut rng, |id| {
                id.starts_with("minecraft:")
            });
            assert_eq!(bundle.len(), 2);
            for (id, count) in bundle {
                assert_eq!(id, "minecraft:diamond");
                assert!((2..=3).contains(&count));
            }
        }

        // When all custom entries are uninstalled, fall back gracefully to built-in defaults.
        cfg.tables[BagTier::Rare as usize] = config::TierLootTable {
            rolls_min: 2,
            rolls_max: 2,
            entries: vec![CustomLootEntry {
                item_id: "missing_mod:ghost_item".to_owned(),
                min: 1,
                max: 1,
                weight: 10,
            }],
        };
        let fallback = roll_loot_bundle_resolved(BagTier::Rare, &cfg, &mut rng, |id| {
            id.starts_with("minecraft:")
        });
        assert!(!fallback.is_empty());
        for (id, _) in fallback {
            assert!(id.starts_with("minecraft:"));
        }
    }

    #[test]
    fn drop_chance_config_mapping_respects_boss_flag() {
        let mut cfg = LootBagsConfig::default();
        assert_eq!(cfg.drop_chance(MobClass::StandardHostile), (800, 10_000));
        assert_eq!(cfg.drop_chance(MobClass::StrongHostile), (1_600, 10_000));
        assert_eq!(cfg.drop_chance(MobClass::Boss), (10_000, 10_000));

        cfg.boss_guaranteed_drop = false;
        cfg.strong_hostile_drop_chance = 0.25;
        assert_eq!(cfg.drop_chance(MobClass::Boss), (2_500, 10_000));
    }
}
