# Simulated blocks in Pumpkin

Every `simulated:` block is a real block on the server when the `simulated` mod is switched on in the mods config: it has its own registry id and states from the client's registry dump, so it can be placed, broken and saved, and the client renders it with its own mod code. This file tracks which of those blocks also *do* something on the server.

The list is the Simulated of Create: Aeronautics 6.0.10 for 1.21.1 (`SimBlocks`), checked against the dump's 95 `simulated:` blocks. Rows with a `<colour>` stand for all sixteen colours.

Status means the same as in the Create doc:

- **ported**: the server runs the block's behaviour.
- **partial**: some of it; the gap is in the last column.
- **inert**: the block exists and nothing else happens on the server.
- **static**: nothing to port (crafting components, or behaviour the client computes itself).

Ports live in `crates/pumpkin-core/src/mods/simulated/` (one module per kind of block), `mods/sails.rs` for the symmetric sails and `mods/glue.rs` for the glue. What the blocks then do to sub-levels is the physics' (`crates/pumpkin-sublevel/src/lib.rs`), fed every tick from `crates/pumpkin-core/src/world/sublevel/mod.rs`. The screens, the drags and the rendering are the client's own code; the server speaks Simulated's packets (the channel ids of `VeilPacketManager.create("simulated", "0.1")` are the constants at the top of `simulated/mod.rs`). When a block is ported, move its status here.

## Summary

| Group | Blocks | Ported | Partial | Inert |
|:--|--:|--:|--:|--:|
| Physics assembly and holding | 3 | 3 | 0 | 0 |
| Handles | 18 | 18 | 0 | 0 |
| Symmetric sails | 16 | 16 | 0 | 0 |
| Kinetics | 24 | 24 | 0 | 0 |
| Redstone | 6 | 6 | 0 | 0 |
| Sensors and lasers | 7 | 7 | 0 | 0 |
| Displays and input | 17 | 17 | 0 | 0 |
| Docking and rope | 4 | 4 | 0 | 0 |
| **All** | **95** | **95** | **0** | **0** |

So every Simulated block does what it does in Simulated.

## Physics assembly and holding

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `physics_assembler` (`face`, `facing`) | a lever that freezes a contraption: the one its sticky side touches becomes a sub-level, gathered as Simulated gathers one (glue, slime and honey, fastenings); once the assembler itself rides in a sub-level, the lever melts that back into the world instead. The client pulls the lever and says so | ported | |
| `spring` (`facing`, `size`) | a link between two blocks, in the world or on contraptions, that holds them a set length apart. The client picks both ends and the server places the pair, each spring facing the other; the physics (`pumpkin_sublevel::Spring`) is fed every tick from what the springs remember | ported | |
| `merging_glue` (`facing`) | two glue blocks that draw two sub-levels together into one craft: the controller's draws the lighter one in until it is laid into the heavier one's plot, turned to fit. Placed from a slime ball (`#simulated:merging_glue`) with the client picking both ends | ported | |

## Handles

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `<colour>_handle` (16), `copper_handle`, `iron_handle` (`axis_along_first`, `facing`) | a bar to hold a contraption by: the client runs the hold and says what it wants each tick, the server pulls the contraption (`simulated:update_player_handle`, `simulated:players_holding_handles`); a player holding one without sneaking climbs it and pulls nothing | ported | |

## Symmetric sails

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `<colour>_symmetric_sail` (16) (`axis`) | a sail lying across an axis, taking the air as Create's sails do (`world/sublevel/aero.rs`); a sail in hand continues it, a dye recolours it, the wrench turns it, and the sails hold each other across their axis | ported | |

## Kinetics

These are Create kinetic blocks: each keeps Create's speed, source and network in its own NBT (`mods/create/kinetics/`). Blocks with a second cell at the same place (`ExtraKinetics`) keep it under their own tag.

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `<colour>_portable_engine` (16) (`facing`, `lit`) | burns furnace fuel to turn the shaft on its face at 32 RPM, twice that superheated, and eats a cake set in front of it; a comparator reads its burn time | ported | |
| `auger_shaft`, `auger_cog` (`axis`, `cog`, `encased`, `section`, and `down`/`up`/`north`/`south`/`east`/`west` per side) | screws that carry stacks of items along a line at the speed they turn, taking a stack from the inventory behind them and handing it on; an auger cogwheel has a small cogwheel around it | ported | |
| `directional_gearshift` (`axis_along_first`, `facing`, `left_powered`, `right_powered`) | a shaft whose far half turns with the source, against it, or stands still, by which of its two sides redstone powers; a sequenced gearshift's programme passes through it | ported | |
| `steering_wheel` (`facing`, `on_floor`, `waterlogged`) | a wheel turned by hand or by the drag of the view while it is held; it turns the shaft under it by the angle it has turned, up to a limit, and gives its angle to comparators. The client owns the drag and sends the angle it settles on | ported | |
| `torsion_spring` (`facing`, `powered`) | turned from behind, its output shaft turns a set angle ahead of it and holds it while powered; a sequenced gearshift bounds the angle. The output is a second cell at the same place (`TorsionOutput`), a generator that winds back when the block is no longer powered | ported | |
| `analog_transmission` (`axis`, `powered`) | a shaft with a cogwheel at its side that turns at a ratio set by the redstone signal the block gets, 1:1 without a signal and apart at 15; the cogwheel is the second cell (`ExtraCogwheel`) | ported | |
| `swivel_bearing` (`assembled`, `facing`, `powered`), `swivel_bearing_link_block` (`facing`) | a kinetic block whose cogwheel at its side (`ExtraKinetics`, `SwivelCog`) assembles the blocks in front of it, the bearing itself left where it stands, into a plate sub-level hinged about the way the bearing faces, and turns that plate by its rotation, 0.3 degrees a tick per RPM up to 96; the plate is the link block at the bearing's own place in the plot, kinetically one with the bearing wherever the two are parked; a bearing that locks (always, by default, unlocked by default, or never, by its value box) holds the plate where it is, a sequenced gearshift bounds the angle, and an empty hand on either lays the structure back where it was | ported | the wrench on the bearing (disassembly and turning); with nothing in front of it the plate stands one block ahead of the bearing, not around its hub |

## Redstone

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `throttle_lever` (`face`, `facing`, `inverted`) | a lever whose handle sets a signal from 0 to 15 while the player holds it and moves the view; the client sends each signal it settles on, the server keeps it and lets the neighbours know a moment after a change; the wrench swaps which end of the handle is 15 | ported | |
| `redstone_inductor` (`facing`, `inverted`, `powered`), `redstone_accumulator` (`facing`, `inverted`, `powered`, `powering`, `side_powered`) | diodes whose signal moves one step at a time: the inductor's output walks to the signal behind it, the accumulator's climbs while a signal is behind it and falls while one is beside it, a step every so many ticks; either inverts on a redstone signal | ported | |
| `directional_linked_receiver`, `modulating_linked_receiver` (`facing`, `powered`) | two blocks that take a Create redstone link network's signal by where the transmitters stand: the directional one gives the more the closer a transmitter is to the way it faces, the modulating one by a transmitter's distance, between a minimum and a maximum it is set to; both give their signal to the block in front | ported | |
| `redstone_magnet` (`facing`, `powered`) | powered, acts on every other magnet near it, drawing or pushing each by the way they face; the pairs run in the physics | ported | |

## Sensors and lasers

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `altitude_sensor` (`dial`, `face`, `facing`), `gimbal_sensor` (`axis`), `velocity_sensor` (`axis_along_first`, `facing`, `powered`) | read a contraption's motion and answer with redstone on each side: the height it is at (within the range set from its screen, `simulated:configure_altitude_sensor`), how far it leans from level, its speed along its axis | ported | |
| `laser_pointer` (`facing`, `inverted`, `powered`), `laser_sensor` (`facing`, `powered`, `target`), `optical_sensor` (`facing`, `powered`, `target`) | a pointer that throws a beam of a colour as long as its range says, carrying the signal the pointer gets; a sensor the beam lands on gives that signal out, by its colour filter; an optical sensor sees the block its beam lands on | ported | |
| `navigation_table` (`facing`) | a plate that holds a navigation target item (a compass, a recovery compass, a filled map or a redstone magnet) and gives the sides around its face a redstone signal by how far each side points at the target; placed on the face it is clicked on | ported | |

## Displays and input

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `<colour>_nameplate` (16) (`facing`, `position`) | a sign-like plate that hangs on a wall or stands in a row, showing a name in a text colour; the leftmost of a row is its controller and holds the name, the colour, the glow and the wax for the row, the others show what it holds | ported | |
| `linked_typewriter` (`facing`, `powered`) | a block a player stands at and types on, each key sending a Create redstone link network's frequency while it is held down; a key is bound to a frequency pair in the typewriter's key editor screen, with a linked controller held in hand, or with the typewriter item | ported | |

## Docking and rope

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `docking_connector` (`extended`, `facing`, `powered`), `paired_docking_connector` (`facing`) | a connector that, powered, pushes its plate (the paired block) out in front of it and pairs with the extended connector facing it within four blocks: the pair's magnetic pull and alignment turn (`DockingConnectorPair`) draw the crafts together until, within 20 degrees and half a block, the feet lock and a constraint pins the two tips together (`ConstraintSmoother`); a locked pair shares its slot and tank, a comparator reads 15 when docked and the nearest connector's distance before; unpowered, the pair lets go and the plate goes | ported | the battery has nothing to feed yet, the ComputerCraft wire, the creative player's break taking the connector with the plate |
| `rope_connector`, `rope_winch` (`axis_along_first`, `facing`), `rope_coupling` (item) | a rope strand tied between two rope holders, in the world or on contraptions, with the coupling item (`simulated:rope_first_connection` remembers the first holder; sneaking clears it); the winch of the two owns the strand and winds it in and out as it turns, a segment at a time, never past 40 blocks and not in while the rope is stretched; the points run in the physics as Sable's rope joints (`pumpkin_sublevel::RopeStrand`) and go to the clients as `simulated:rope_data` / `simulated:rope_stopped`, with `simulated:ride_rope` and `simulated:break_rope` coming back; shears (`#simulated:destroys_rope`) on either holder cut the rope and give the coupling back, as does breaking a holder; a holder that joins a craft keeps its rope; a threshold switch reads the winch's rope length | ported | the rope's chips fly without their scatter as it goes; the stretched winch's smoke is the client's own |

## Items and entities of the mod

Not blocks, listed so that nothing of the mod is forgotten:

| | What it is | Status |
|:--|:--|:--|
| `simulated:honey_glue` (item and entity) | super glue that reaches further and needs no path, whose faces can be dragged once it stands | ported (`mods/glue.rs`) |
| `simulated:creative_physics_staff` (item) | the creative tool that drags and locks sub-levels, with the beams and drag sessions the other players see | ported (`simulated/physics_staff.rs`) |
| `simulated:spring` (item) | places a pair of springs between two blocks | ported |
| `simulated:auger_shaft`, `simulated:auger_cog` (items) | the augers, with the data components their items carry | ported |
| `simulated:contraption_diagram` (item and entity) | a diagram of a sub-level's forces and mass, opened by using the item on a contraption | inert |
| `simulated:plunger_launcher` (item), `simulated:launched_plunger` (entity) | fires a rope-attached plunger; two fired plungers connect and pull what they are attached to together | inert |
| `simulated:rope_coupling` (item) | ties a rope strand to its holders | inert |
| `simulated:engine_assembly`, `incomplete_engine_assembly`, `gyroscopic_mechanism`, `incomplete_gyroscopic_mechanism` | crafting components | static |

## Tags the server reads

`#simulated:handles` and `#simulated:symmetric_sails` say which blocks are handles and sails, `#simulated:non_movable` which blocks no assembly moves, `#simulated:merging_glue` which items place the merging glue (slime balls) and `#simulated:spring_adjuster` which set a spring's length; the assembly reads `#aeronautics:envelope` for what holds a balloon together, as the Aeronautics doc says. `ExtraCogwheel`, `SwivelCog` and `TorsionOutput` are the NBT tags of the second kinetic cells, not tags of blocks.
