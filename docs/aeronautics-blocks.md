# Create: Aeronautics blocks in Pumpkin

Every `aeronautics:` block is a real block on the server when the `aeronautics` mod is switched on in the mods config: it has its own registry id and states from the client's registry dump, so it can be placed, broken and pushed like any other block. What the block then *does* is what this doc tracks.

The list is the Aeronautics of the pack's dump: 43 `aeronautics:` blocks, with their tags (`aeronautics:envelope`, `airtight`, `levitite` and the catalyzer tags) and the Sable tags that give them mass and drag. Create's own blocks are in [create-blocks.md](create-blocks.md). Aeronautics builds on Simulated and Sable: a balloon or a propeller only does anything on an assembled sub-level, so "ported" here means the block plays its part in the physics of `pumpkin-sublevel`, not that it has a block entity of its own.

Status means the same as in the Create doc:

- **ported**: the server runs the block's behaviour.
- **partial**: some of it; the gap is in the last column.
- **inert**: the block exists and nothing else happens on the server.

The physics is in `crates/pumpkin-sublevel/src/aero.rs` (balloons, lift, drag) and described per block in `crates/pumpkin-core/src/world/sublevel/aero.rs` (`aerodynamic_kind`); the propellers are in `crates/pumpkin-core/src/mods/create/contraption/propeller.rs` with their thrust in `world/sublevel/propeller.rs`.

## Summary

| Group | Blocks | Ported | Partial | Inert |
|:--|--:|--:|--:|--:|
| Propellers and propeller bearings | 5 | 5 | 0 | 0 |
| Balloon skin: envelopes and encased shafts | 32 | 32 | 0 | 0 |
| Heaters: hot air burner and steam vent | 2 | 2 | 0 | 0 |
| Levitite | 3 | 3 | 0 | 0 |
| Mounted potato cannon | 1 | 1 | 0 | 0 |
| **All** | **43** | **43** | **0** | **0** |

All 43 `aeronautics:` blocks are ported.

## Propellers and propeller bearings

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `aeronautics:wooden_propeller`, `andesite_propeller`, `smart_propeller` | turned from behind (the smart one from the floor or the ceiling it hangs from), spool towards `speed × 3/10` degrees a tick and push their sub-level back along the way they face, by `1.0 × speed × 10/3` less what its own motion through the air takes and by the air pressure; their airflow pushes entities standing in it, sneaking players less; a wrench on the blades flips `reversed`; the smart one swivels with its sub-level's tilt | ported | |
| `aeronautics:propeller_bearing`, `gyroscopic_propeller_bearing` | takes the sails in front of it, glued or stuck as any contraption, into an `aeronautics:propeller_bearing_contraption` entity (2 sails or more) that turns the slower the more sails there are; thrust `sails^1.5 × speed × 10/3 × 0.2` along its facing, its airflow pushes entities; the value box picks the thrust direction; it stays assembled when its network stops, and an empty-hand click winds it down to where its sails look the same and places them back; the gyroscopic one turns its thrust with its sub-level's tilt, within 12 degrees, unless powered | ported | |

The physics constants are Aeronautics' server config defaults. These rows used to sit in the Create doc.

## Balloon skin: envelopes and encased shafts

A balloon is the air sealed in by `#aeronautics:airtight` blocks: the 32 envelope blocks, and wool. On an assembled sub-level, every airtight block is skin: it weighs a quarter (`sable:super_light`) and drags the air at 0.33 (`balloon_drag.json`). The air the skin closes off is a balloon that a heater below fills; it lifts, stabilises the craft and leaks through holes (`pumpkin-sublevel/src/aero.rs`). Envelopes hold each other when an assembly is gathered (`world/sublevel/attachment.rs`, Aeronautics' `AeroBlockMovementChecks`), so a balloon does not come apart from its basket.

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `aeronautics:<colour>_envelope` (16 colours) | the skin of a balloon: airtight, light, a drag point; a dye recolours it, and when it already has that colour the dye spreads to the envelopes next to it, or through every envelope connected to it (up to 125); anything falling on it bounces (65 % of its speed for the living, less for the rest) and takes no fall damage; pick block gives the envelope of that colour | ported | |
| `aeronautics:<colour>_envelope_encased_shaft` (16 colours, `axis` x/y/z) | the skin with a shaft through it: airtight where it stands, and a kinetic block that carries rotation along its axis like any encased shaft, with the block entity the client animates; a shaft in hand on an envelope encases it, a wrench gives the envelope back | ported | |

## Heaters

A heater casts up to 80 blocks up its column: the first thing with a collision shape above it has to be an envelope, and the cell under it is where its balloon fills from; anything else above it, and it heats nothing. The balloon is every cell a flood from there reaches upwards and sideways under the roof, plus the pockets hanging below it; solid blocks inside it hold no gas, so its capacity is its number of air cells. The gas takes 9 seconds to fill (faster when far from its target), lifts 1.5 block masses per cubic metre, thins with the air pressure above sea level, and a hole in the skin vents the balloon from the controller, the topmost heater's cell, downwards. A heater's output follows the redstone signal reaching it, 0 to 15 (`signal_at` in `world/sublevel/aero.rs`).

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `aeronautics:adjustable_burner` (`powered`, `variant` fire/soulful) | Aeronautics' hot air burner: feeds its balloon `hotAirAmount × signal / 15` cubic metres, `hotAirAmount` a scroll value from 5 to 500 (500 by default); its block entity tells the client how full the balloon is; the `variant` is the flame's look, swapped by the item used on it | ported | |
| `aeronautics:steam_vent` (`facing`, `powered`, `variant` gold/iron, `waterlogged`) | a vent on a boiler: feeds its balloon `steamAmount × efficiency × signal / 15`, `steamAmount` a scroll value from 50 to 5000 (5000 by default) and `efficiency` the engine's, 0 to 1, from the boiler it sits on (Create's fluid tank, `mods/create/fluids/tank.rs`); with no boiler it heats nothing; vents next to each other share the strongest signal | ported | |

Pumpkin has one lifting gas, so a steam balloon lifts exactly like a hot air one of the same volume, as Aeronautics' two gas types have the same lift and timing.

## Levitite

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `aeronautics:levitite`, `aeronautics:pearlescent_levitite` | `#aeronautics:levitite`: a floating material that holds its own weight and no more, so a sub-level of levitite hovers; it cannot ascend by itself | ported | |
| `aeronautics:levitite_blend` (`level` 0 to 15) | the blend the levitite grows from: a catalyzer block next to it (torch, campfire, fire, magma, a lit blaze burner) starts a crystallization that spreads through the blend and turns it into levitite; soul fire, a soul campfire or a soul torch give pearlescent levitite instead, and coal blocks or netherrack (soul sand, soul soil) next to the blend bias the spread that way; clay, coarse dirt, mud and packed mud break in the process (`levitite_breakable`); a catalyzer item used on the blend starts it too (`aeronautics:levitite_blend_crystallize`). The blend is a source block here, as Create's honey is, not a flowing fluid | ported | the blend flowing like a fluid |

## Mounted potato cannon

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `aeronautics:mounted_potato_cannon` (`facing`, `axis_along_first`, `powered`, `blocked`) | a `DirectionalAxisKineticBlock` potato cannon (4 SU) with a 9-slot ammo inventory accepting Create's potato cannon foods (via right-click, hoppers, funnels, chutes; sneak-click extracts, comparator output reflects fullness); fires `create:potato_projectile` shots when redstone-powered and not `blocked` (faster reload and higher muzzle velocity with kinetic RPM), transforming spawn pose/velocity and applying recoil on sub-levels (`aeronautics/mounted_potato_cannon.rs` on `create/potato_cannon.rs`) | ported | |

## Items and entities of the mod

Not blocks, listed so that nothing of the mod is forgotten:

| | What it is | Status |
|:--|:--|:--|
| `aeronautics:aviators_goggles` | a helmet (`BaseArmorItem`) | the item exists; armour from modded items is not ported |
| `aeronautics:end_stone_powder` | a crafting ingredient (crushed end stone) | static |
| `aeronautics:levitite_blend_bucket` | a bucket of levitite blend | ported |
| `aeronautics:music_disc_cloud_skipper` | a music disc | inert |
| `aeronautics:propeller_bearing_contraption` (entity) | the sails a propeller bearing assembled | ported (`contraption/propeller.rs`) |
| `aeronautics:gust` (entity) | the gust a leaking balloon spawns at its hole: a recoil impulse, 3 per game tick for 6 ticks, costing a cubic metre of gas | ported (`aeronautics/gust.rs`) |

## Tags the server reads

`aeronautics:airtight` (the envelopes and wool) and `aeronautics:levitite` decide a block's part in the physics; `aeronautics:envelope` is what holds each other in an assembly; the catalyzer tags (`levitite_catalyzer`, `levitite_soul_catalyzer`, the adjacent ones and `levitite_catalyzer_no_consume`) and `levitite_breakable` say what starts a crystallization and what it breaks. Sable's tags apply to these blocks too: the envelopes are `sable:super_light`, and `balloon_drag.json` gives every airtight block its `simple_drag` material.

## Other namespaces of the pack

Two more mods have blocks in the dump. Simulated's 95 blocks (the physics assembler, handles, symmetric sails, springs, sensors, the redstone magnet, the swivel bearing, docking and rope) are in [simulated-blocks.md](simulated-blocks.md). Offroad's 3 blocks (`offroad:borehead_bearing`, `rockcutting_wheel`, `wheel_mount`) and its `borehead_contraption_entity` are in [offroad-blocks.md](offroad-blocks.md): all 3 are ported now that `BlockStateId` is `u32`.
