# Offroad blocks in Pumpkin

The list is Offroad of the pack's dump: 3 `offroad:` blocks and one entity type. Offroad builds on Create's contraptions: a borehead bearing takes rock cutting wheels and storage into a contraption and mines with the wheels. Create's own blocks are in [create-blocks.md](create-blocks.md), Simulated's in [simulated-blocks.md](simulated-blocks.md).

- **ported**: the server runs the block's behaviour.
- **partial**: some of what the block does in Offroad runs here; the gaps are named.
- **inert**: the block exists and nothing else happens on the server.
- **blocked**: the behaviour is written, but the dump does not let the server represent the block (see below).

Ports live in `crates/pumpkin-core/src/mods/offroad/`. `O:` is `dev.ryanhcode.offroad`.

## Summary

| Group | Blocks | Ported | Partial | Inert | Blocked |
|:--|--:|--:|--:|--:|--:|
| Borehead | 2 | 2 | 0 | 0 | 0 |
| Wheel mount | 1 | 1 | 0 | 0 | 0 |
| **All** | **3** | **3** | **0** | **0** | **0** |

## State id capacity

`BlockStateId` is a `u32` (with direct chunk palettes sizing their bit-width dynamically from `mods::state_count()`), so all 65,593 block states in the pack's dump (`minecraft` 26,684, `create` 31,389, `simulated` 7,282, `aeronautics` 210, `offroad` 28) fit with zero unfitted blocks, including `create:veridium_pillar` and all 3 `offroad:` blocks.

## Borehead

| Block | What it does | Status | Gaps |
|:--|:--|:--|:--|
| `borehead_bearing` (`axis_along_first`, `facing`), `rockcutting_wheel` (`axis_along_first`, `facing`), `offroad:borehead_contraption_entity` | a `DirectionalAxisKineticBlock` bearing (impact 8 SU a wheel) that, with a network speed, takes the wheels and the mounted storage in front of it into a `offroad:borehead_contraption_entity`; the contraption turns at a quarter of the network's angular speed, lerped by a mass of five a wheel (ten wheels counted at least), and only the wheels act on it; each wheel tells the bearing where it rolls, and every breakable block within 1.5 of that point (a box with corners rounded by a block) gains progress by the bearing's breaking speed (×5, ×10 for `#offroad:borehead_effective`, ×100 for super effective; slower the more blocks are mined at once) until it breaks at 10, its drops going into the contraption's storage and the leftovers dropping; nothing fitting stalls the bearing (a quarter of the speed, no mining) until the storage has room, then ten ticks; the clients tracking the bearing hear the progress as `offroad:borehead_sync_blocks`; a click on a running bearing winds it down (`BearingSlowdownController`, the longer the more wheels, at most 30 ticks) and places the contraption back where it was assembled, as does the wrench; a wheel is fastened to everything it touches but what it faces, and holds nothing on that side | ported | the stress tooltip, the `LevelAccelerator` cache, the goggles' "too many items" exception line, and the client's wheel spin are the client's or cosmetic |

## Wheel mount

| Block | What it does | Status | Gaps |
|:--|:--|:--|:--|
| `wheel_mount` (`facing`) | a `HorizontalKineticBlock` (rear shaft, 4 SU when a tire is mounted) with one slot for a tire (`offroad:small_tire`, `tire`, `large_tire`, `monstrous_tire`, `rockcutting_wheel`, and Create's `flywheel`, `water_wheel`, `large_water_wheel`, `crushing_wheel`, `mechanical_roller`), right-click to install/remove, scroll value box for suspension strength (1–50, default 10); on a sub-level (`world/sublevel/wheel.rs`) casts 3 downward rays spaced along its axle (ignoring its own sub-level), pushes the sub-level with a spring and damper scaled by `Physics::inverse_normal_mass`, applies lateral anti-slip friction, brakes from top redstone power, steers from side redstone signals, drives from kinetic RPM, and tracks roll angle | ported | tire properties are keyed by item registry id since the dump omits item data components |
