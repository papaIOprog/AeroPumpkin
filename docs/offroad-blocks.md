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
| Borehead | 2 | 0 | 0 | 0 | 2 |
| Wheel mount | 1 | 0 | 0 | 1 | 0 |
| **All** | **3** | **0** | **0** | **1** | **2** |

## The blocker: the dump has more block states than the server can hold

`BlockStateId` is a `u16`: the server knows 65536 block states. The pack's dump has 65593 (`minecraft` 26684, `create` 31389, `simulated` 7282, `aeronautics` 210, `offroad` 28), and a client's block state ids are the client's registry ids, sent on the wire in block updates and chunk palettes, so they cannot be renumbered. The last 57 states are unknown to the server ("4 blocks of the profile have more states than a world can hold"): `create:veridium_pillar` (29 of its 48), `offroad:borehead_bearing` (12), `offroad:rockcutting_wheel` (12) and `offroad:wheel_mount` (4). Placing any of them does nothing.

Widening `BlockStateId` past 65536 (the generated tables regenerated, the chunk palettes, every `as_u16()` on a state) is the fix, and until it lands nothing in this file can be checked in-game. The borehead's behaviour is written and unit-tested; the wheel mount's is not written, because it has a second blocker (below).

## Borehead

| Block | What it does | Status | Gaps |
|:--|:--|:--|:--|
| `borehead_bearing` (`axis_along_first`, `facing`), `rockcutting_wheel` (`axis_along_first`, `facing`), `offroad:borehead_contraption_entity` | a `DirectionalAxisKineticBlock` bearing (impact 8 SU a wheel) that, with a network speed, takes the wheels and the mounted storage in front of it into a `offroad:borehead_contraption_entity`; the contraption turns at a quarter of the network's angular speed, lerped by a mass of five a wheel (ten wheels counted at least), and only the wheels act on it; each wheel tells the bearing where it rolls, and every breakable block within 1.5 of that point (a box with corners rounded by a block) gains progress by the bearing's breaking speed (×5, ×10 for `#offroad:borehead_effective`, ×100 for super effective; slower the more blocks are mined at once) until it breaks at 10, its drops going into the contraption's storage and the leftovers dropping; nothing fitting stalls the bearing (a quarter of the speed, no mining) until the storage has room, then ten ticks; the clients tracking the bearing hear the progress as `offroad:borehead_sync_blocks`; a click on a running bearing winds it down (`BearingSlowdownController`, the longer the more wheels, at most 30 ticks) and places the contraption back where it was assembled, as does the wrench; a wheel is fastened to everything it touches but what it faces, and holds nothing on that side | blocked | not run in-game (state ids); the stress tooltip, the `LevelAccelerator` cache, the goggles' "too many items" exception line, and the client's wheel spin are the client's or cosmetic |

## Wheel mount

| Block | What it does | Status | Gaps |
|:--|:--|:--|:--|
| `wheel_mount` (`facing`) | a `HorizontalKineticBlock` with one slot for a tire (`#offroad:tire` component: `small_tire`, `tire`, `large_tire`, `monstrous_tire`, the rock cutting wheel, and Create's flywheel, water wheels, crushing wheel and roller); on a sub-level it casts down from three points along its axle for the ground (its own sub-level ignored), and pushes the sub-level there with a spring and damper by the suspension strength (its value box, 10 by default), the tire's friction braking what slides, a redstone signal above braking, and the redstone signals at its sides steering the axle; the tire's angle follows the ground it rolls over | inert | blocked twice: the block's 4 states are past the server's limit, and the dump has no item components, so no item would read as a tire; the physics needs the sub-level's normal mass at a point (`MassData.getInverseNormalMass`) |
