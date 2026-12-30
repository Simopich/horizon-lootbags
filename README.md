# LootBags (Horizon Mod)

Original MIT-licensed pure Rust/WASM **LootBags** mod for Horizon (`api = "0.2"`, Skyblock & Android/pad friendly).

## Features

- **5 Tiered Drawstring Loot Bags** (`common_bag`, `uncommon_bag`, `rare_bag`, `epic_bag`, `legendary_bag`):
  - Right-click to open and receive a tier-scaled bundle of vanilla items (overflow is dropped directly at your feet with no pickup delay, locked to you).
  - Sound feedback and action-bar summary on open; color-coded tooltips showing tier and recycle value.
  - Shapeless **4× lower-tier → 1× higher-tier** upgrade recipes work on any crafting grid for quick pad-friendly upgrading.
- **Hostile Mob Drops** (`Hooks::living_drops`):
  - Standard hostile mobs: ~8% drop chance (weighted toward Common/Uncommon).
  - Strong / Nether / End / Raid hostile mobs: ~16% drop chance (better odds for Uncommon/Rare/Epic).
  - Bosses (`ender_dragon`, `wither`, `warden`, `elder_guardian`): 100% drop chance (Rare/Epic/Legendary).
- **Bag Recycler** (`lootbags:bag_recycler`):
  - Accepts loot bags via GUI or hoppers (`ITEMS` capability) and converts them into stored recycle points (`Common=1`, `Uncommon=4`, `Rare=16`, `Epic=64`, `Legendary=256`).
  - Simple GUI with `<` / `>` tier selector and a **Craft** button to turn points into any tier of bag.
  - Comparator output proportional to stored points.
- **Bag Opener** (`lootbags:bag_opener`):
  - Accepts loot bags in slot 0 via GUI or hoppers (`ITEMS` capability).
  - Opens 1 bag every 20 ticks (1 second) into a 3×3 output buffer.
  - Automatically exports rolled loot upward into a container directly above (`Direction::Up` → `Direction::Down`).
  - Comparator output proportional to output buffer fullness.

## Configuration & Custom Loot Tables

LootBags registers two **server** config files under `config/` (world-specific overrides in `<world>/serverconfig/` take precedence and hot-reload automatically):

- **`config/lootbags-server.toml`** — mob drop chances (`hostile_drop_chance`, `strong_hostile_drop_chance`, `boss_guaranteed_drop`) and optional inline `*_table_json` overrides (`common_table_json`, `uncommon_table_json`, `rare_table_json`, `epic_table_json`, `legendary_table_json`).
- **`config/lootbags-tables.json`** — dedicated JSON file for customizing any of the 5 tiers (`common`, `uncommon`, `rare`, `epic`, `legendary`).

All 5 built-in Rust default loot tables remain active when unconfigured. Custom entries support **soft item resolution**: if an entry references an item from a mod that isn't installed (such as `sky_gadgets:slime_boots`), it is skipped gracefully at roll time without crashing or returning air. If every entry in a custom tier is missing, LootBags falls back to that tier's resolvable default items.

### Example `config/lootbags-tables.json`

Use `"replace": false` to **append** modded items onto a tier's built-in defaults, or omit it / use a bare JSON array to **replace** the tier's entries:

```json
{
  "rare": {
    "replace": false,
    "entries": [
      { "item": "sky_gadgets:slime_boots", "min": 1, "max": 1, "weight": 6 }
    ]
  },
  "epic": {
    "replace": false,
    "entries": [
      { "item": "sky_gadgets:slime_sling", "min": 1, "max": 1, "weight": 6 }
    ]
  },
  "legendary": {
    "replace": false,
    "rolls_min": 3,
    "rolls_max": 5,
    "entries": [
      { "item": "sky_gadgets:angel_ring", "min": 1, "max": 1, "weight": 4 }
    ]
  }
}
```

## Building & Testing

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo horizon-mod build --wasm
cargo horizon-mod check target/horizon-mod/lootbags.hmod
```

## License

MIT — Copyright (c) 2026 Simopich.
All textures are original `16×16` pixel art generated from explicit hand-authored pixel grids.
