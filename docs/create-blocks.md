# Create blocks in Pumpkin

Every `create:` block is a real block on the server when the `create` port is switched on in the mods config: it has its own registry id and states from the client's registry dump, so it can be placed, broken and saved, and the client renders it with its own mod code. This file tracks which of those blocks also *do* something on the server.

The list is Create 6.0.10 for 1.21.1 (`AllBlocks` and `AllBlockEntityTypes`), checked against the dump's 643 `create:` blocks. Rows with a `*` stand for every block the pattern matches.

Status:

- **ported**: the server runs the block's behaviour.
- **partial**: some of it; the gap is in the last column.
- **inert**: the block exists and nothing else happens on the server.
- **static**: nothing to port (decoration, or behaviour the client computes itself).

Ports live in `crates/pumpkin-core/src/mods/create/` (kinetics in `kinetics/`, contraptions in `contraption/`, item logistics in `logistics/`, fluids and steam in `fluids/`, redstone in `redstone.rs`), `mods/sails.rs` for the sails and `mods/glue.rs` for the glue. When a block is ported, move its status here.

## Summary

| Group | Blocks | Ported | Partial | Inert | Static |
|:--|--:|--:|--:|--:|--:|
| Rotational networks | 22 | 22 | 0 | 0 | 0 |
| Generators | 26 | 26 | 0 | 0 | 0 |
| Kinetic actors and machines | 17 | 17 | 0 | 0 | 0 |
| Contraptions | 40 | 38 | 2 | 0 | 0 |
| Item logistics | 55 | 55 | 0 | 0 | 0 |
| Fluids | 13 | 13 | 0 | 0 | 0 |
| Redstone and displays | 35 | 35 | 0 | 0 | 0 |
| Processing | 3 | 3 | 0 | 0 | 0 |
| Utility blocks | 33 | 33 | 0 | 0 | 0 |
| Trains | 8 | 8 | 0 | 0 | 0 |
| Sails | 17 | 17 | 0 | 0 | 0 |
| Decoration and materials | 374 | 245 | 0 | 0 | 129 |
| **All** | **643** | **512** | **2** | **0** | **129** |

So 512 blocks do something, 2 do part of it (`mechanical_bearing` and `portable_fluid_interface` without mounted fluid storage), **0 are inert**, and 129 are pure static full blocks.

## Rotational networks

The kinetic network is ported (`mods/create/kinetics/`): every block below keeps Create's speed, source and network in its own NBT, so the client's animations follow the server. Stress impact and capacity are constants for now, until the dump tool writes Create's stress values per block.

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `shaft`, `andesite_encased_shaft`, `brass_encased_shaft`, `metal_girder_encased_shaft` | carries rotation along its axis; a casing in hand encases a placed shaft, a shaft in hand on a shaft goes on at the end of its line, and a sneaking wrench takes an encased shaft's casing off | ported | the girder one only from encasing |
| `cogwheel`, `large_cogwheel` | gears that mesh sideways (1:1 small-small, 2:1 small-large, the small one diagonally) and diagonally (1:1 large-large) | ported | |
| `andesite_encased_cogwheel`, `brass_encased_cogwheel`, `andesite_encased_large_cogwheel`, `brass_encased_large_cogwheel` | a cogwheel in a casing, with a shaft only on the ends it was given (`top_shaft`/`bottom_shaft`); a casing in hand encases a placed cogwheel and gives it a shaft wherever one already meets it, a wrench on an end gives or takes that end's shaft, anywhere else turns it, and sneaking takes the casing off | ported | |
| `gearbox` | passes rotation to all six sides | ported | |
| `clutch` | redstone pulls the two halves apart | ported | |
| `gearshift` | redstone turns the far half the other way | ported | |
| `sequenced_gearshift` | runs a programme of up to five steps (turn an angle, turn a distance, a delay, await a pulse, end), each at its own speed (twice, the same, or backwards); a redstone pulse starts it and carries an awaiting step on; the programme comes from its screen (`create:configure_sequencer`), and a turn-angle step bounds the bearing it turns | ported | |
| `rotation_speed_controller` | turns the large cogwheel lying on it at the speed its value box sets (16 RPM by default), whichever way the controller itself is turned | ported | |
| `encased_chain_drive`, `adjustable_chain_gearshift` | relays rotation along a line of chain drives, across their different shaft axes; the adjustable one's ratio follows the redstone strength (1:1 to 2:1) | ported | |
| `speedometer`, `stressometer` | gauges of the network they sit on: the dial and its colour follow the speed or the load, and a comparator reads the dial | ported | |
| `belt` | a chain of segments between two shafts that carries items and mobs along, hands them to the belt beyond its end or throws them out; dyed, covered by a casing, and a middle segment made a pulley with a shaft; the connector keeps the first shaft on the held stack (`create:belt_first_shaft`, the mod's data components travel with an item), which the client draws its outline from | ported | the funnels, depots and chutes that feed a belt or take from it; the belt tunnels; sloped belts carry nothing up, Pumpkin's movement has no step-up; players are moved by their own client |
| `chain_conveyor` | kinetic wheel (`Axis::Y`, stress 1.0) that links to other conveyors via chains (`create:chain_conveyor_connect`), propagates 1:1 rotation across links, routes packages across multi-hop networks via distance-vector routing, handles player package clicks (`create:chain_package_interaction`) and the players hanging on a chain (`create:chain_conveyor_riding`: no fall damage while hanging, the hanging pose for the other players), and hands off to connected frogports | ported | |
| `creative_motor` | a configurable source (default 16 RPM, max 256) | ported | |

## Generators

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `hand_crank`, `*_valve_handle` | sources turned by hand: using the crank turns it at 32 RPM for ten ticks, sneaking turns it backwards, and tires the player a little; a valve handle turns by the angle its value box sets (45° by default) in the ticks that takes, then needs a moment, turns the bearing it drives just that angle (the `Sequence` a sequenced gearshift passes on too), and a dye recolours it | ported | the crank's turning sound |
| `water_wheel`, `large_water_wheel`, `water_wheel_structure` | turned by fluid flowing against their paddles, read as vanilla's `FlowingFluid.getFlow` has it (a falling column or a slope, a bubble column): 8 RPM for the wheel, 4 for the large one, looked at when placed, when a neighbour changes and every three seconds; a plank block in hand becomes the wheel's material; the large one needs the ring about it free, holds itself with eight structure blocks that go with it, and taking one away takes the wheel | ported | |
| `steam_engine`, `flywheel`, `powered_shaft` | the engine mounts on a fluid tank boiler, converts an aligned `shaft` two blocks out into a `powered_shaft`, and drives it at 16 to 64 RPM (up to 16,384 SU) by boiler size, active/passive heat and pumped water supply; `flywheel` is a 0-SU kinetic passthrough | ported | |
| `steam_whistle`, `steam_whistle_extension` | mounts on a fluid tank boiler, registers with `BoilerData`, extends up to 6 blocks (12 half-steps) with right-click, adjusts pitch/size (`small`/`medium`/`large`) with wrench and powers on redstone | ported | client whistle sound tuning |

## Kinetic actors and machines

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `turntable` | turned from below, turns whatever stands on it at `3/10` degrees a tick per RPM; a player is turned by their own client | ported | |
| `mechanical_drill`, `mechanical_saw` | break the block in front while turning and hurt what stands in them; a saw fells the tree it cuts, and upright cuts the items put on it by the `create:cutting` recipes of the profile, going round the matching ones | ported | the recipes come with a dump of the dump tool 1.1.0's Create section (until then it passes a stack on to a belt beyond it, or throws it out); stonecutting on the saw, the drill's cobblestone optimisation, the saw's particles |
| `deployer` | uses or punches in front (4 SU, `DirectionalAxisKineticBlock`): processes items on belts and depots via `create:deploying`, `create:sandpaper_polishing` and `create:item_application` (honouring `keep_held_item`), applies `create:item_application` onto blocks in world, places blocks into replaceable spaces, attacks/breaks in punch mode, acts on moving contraptions (grabbing from mounted storage, moving wrench toggle and hand swap), supports filter slot, hand swap, wrench mode toggle and redstone lock | ported | fake-player right-click for arbitrary modded/vanilla items |
| `encased_fan`, `nozzle` | fan (2 SU) builds an `AirCurrent` up to 20 blocks (stopped by solid blocks, passing `create:fan_transparent`), pushes entities, lifts/pulls items in vertical chutes, and splashes/smokes/blasts/haunts dropped items and belt/depot stacks through water/fire/lava/soul catalysts; `nozzle` radiates entity push/pull with line-of-sight ray traces and breaks if its fan leaves | ported | horse-to-skeleton-horse haunting |
| `cuckoo_clock`, `mysterious_cuckoo_clock` | turned from behind (1 SU), chimes noon (pig) and dusk (creeper) from world day time; the mysterious one triggers a surprise explosion at noon | ported | |
| `mechanical_press`, `mechanical_mixer`, `millstone` | millstone (4 SU, shaft down + small cog) mills items via `create:milling` from belt/drop/inventory; press (8 SU) presses items in world, on belts and depots via `create:pressing` and compacts items in a basin below via `create:compacting` and 2x2/3x3 shaped compression; mixer (4 SU, small cog, min 30 RPM) mixes `create:mixing` (respecting `HeatCondition`) and shapeless crafting recipes in a basin below | ported | sequenced assembly recipes on press, fluid/potion mixing in mixer |
| `crushing_wheel`, `crushing_wheel_controller` | a pair of wheels turning against each other; the controller between them draws in what enters, crushes items by the `create:crushing` (else `create:milling`) recipes of the profile, hurts the rest, and hands the results to the belt below and beyond, or throws them out; items passing under a controller on a belt are crushed on the way | ported | the recipes come with a dump of the dump tool 1.1.0's Create section; the crushed damage type and the particles |
| `mechanical_crafter` | cogwheel-driven crafting grid (2 SU): `Pointing` target chains merge `GroupedItems` across phases, connected input groups share inventory via `ConnectedInput`, supports `create:crafter_slot_cover`, wrench pointing/edge connections, regular shaped/shapeless (mirrored) and `create:mechanical_crafting` recipes, outputting into belts/inventories or ejecting | ported | |
| `mechanical_arm` | cogwheel-driven arm (floor or ceiling) that selects take/deposit interaction points via `create:s_place_arm` / `create:place_arm`, transfers stacks between depots, belts, chutes, funnels, crushing wheels and vanilla targets with round-robin / forced round-robin / prefer-first selection modes, redstone lock, goggles, held-item retrieval and jukebox dancing | ported | |
| `gantry_shaft`, `gantry_carriage` | shaft line (`start`/`middle`/`end`/`single`, chained redstone power): unpowered translates the carriage and its contraption along the shafts (`create:gantry_contraption`, `create:gantry_update`, sequenced distance limit, world/contraption collision); powered relays rotation bidirectionally across the pinion (`gantry_pinion_modifier`) | ported | |

## Contraptions

Create's moving assemblies. The largest system: blocks are gathered into an entity that is moved, collided and put back. Here a contraption is a sub-level: the bearing gathers the blocks in front of it into one, turns it about its anchor, and places it back at the nearest quarter turn when the network stops, as Create's `StructureTransform` has each block end up. At the end of every tick each non-player entity near one is collided with its blocks, as `ContraptionCollider` does: pushed out of them, and carried along by the surface it stands on (`contraption/collider.rs`); what it moved reaches the clients that same tick, every tick and two ticks of the contraption's motion ahead (a client lerps a mob over three ticks); players are left to Create's client, which collides its own.

A contraption entity is saved in Create's own NBT, with its blocks, their block entities, the super glue and what the mounted storages hold, and so are its controller and the glue entities. A controller that was running keeps running without its entity after a load (a windmill keeps the speed it made) until the entity, loaded with its chunk, finds it again and is taken back (`IControlContraption.attach`); an elevator cabin saved between floors goes on to the floor it was called to. Riders are saved with what carries them (`Entity.saveWithoutId`'s `Passengers`), so a seat keeps whoever sat on it across a restart.

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `mechanical_bearing` | turned by its network, takes the contraption in front of it into a `create:stationary_contraption` entity turning about the bearing's axis at `3/10` degrees a tick per RPM, running drill, saw, harvester, plough, roller, deployer and PSI actors (with stall, breaking, tree felling, crop harvest/replant, tilling, paving, mounted item storage, contraption controls and moving seats); placed immediately when the network stops or the bearing breaks, at the movement mode the value box sets | partial | mounted fluid storage, stabilized sub-contraptions |
| `windmill_bearing` | assembles its sails on an empty-hand click (needs `minimumWindmillSails` = 8 sail blocks) and generates `clamp(sails / 8, 1, 16)` RPM, direction set on its value box; the network turns the contraption | ported | |
| `clockwork_bearing` | turned by its network, takes the line of blocks in front of it (up to 16) as its hour hand and the run of blocks touching its end as its minute hand (a gap leaves none), two `create:stationary_contraption` entities whose angles follow the world time at `3/10` degrees a tick per RPM; the value box picks the hour hand or both; placed back when the network stops or the bearing breaks | ported | |
| `mechanical_piston`, `sticky_mechanical_piston`, `piston_extension_pole`, `mechanical_piston_head` | linear actuator (4 SU, `DirectionalAxisKineticBlock`) pushing and pulling up to 64 extension poles and attached blocks in `create:stationary_contraption` (`create:piston`), supporting movement modes, sequenced distance limits, world/contraption collision, slimeball conversion to sticky, cascading pole/head break and piston head dropping `piston_extension_pole` | ported | |
| `rope_pulley`, `rope`, `pulley_magnet` | vertical linear actuator (4 SU) letting contraptions down and raising them in `create:stationary_contraption` (`create:pulley`), placing `pulley_magnet` + `rope` segments (preserving waterlogging), synchronizing mirror pulleys above the same contraption, movement modes and sequenced distance limits | ported | |
| `elevator_pulley`, `elevator_contact` | an empty-hand click takes the glued or stuck cabin below the pulley into a `create:stationary_contraption` entity (exactly one sideways `redstone_contact` on it names the column of floor contacts it travels), and the pulley lets it down and draws it up at up to 1.99 blocks a tick, easing into the floor called; a floor is called by powering its contact or from the cabin's controls (`elevator_set_floor`), the column's contacts get numbered as floors (`configure_elevator_contact` names them, `request_floor_list`/`update_elevator_floors` serve the controls), and the contact the cabin stops at powers what stands beside it; a second click puts the cabin back | ported | |
| `linear_chassis`, `secondary_linear_chassis` | take the blocks in line with them along, as far as their range, from each end slime or glue made sticky | ported | |
| `radial_chassis` | takes the blocks around it within its range, from each sticky side | ported | |
| `sticker` | redstone rising edge toggles `extended`: attaches to and drags the block in front while extended, non-supportive when retracted, slime bounce when facing up, wrenchable | ported | |
| `contraption_controls` | toggles filtered (`create:contraption_controlled`) or all actors when clicked stationary, on redstone edge, or on a moving contraption (`create:contraption_actor_toggle`), preserving `Disabled` state across assembly/disassembly | ported | |
| `cart_assembler`, `minecart_anchor` | mounts over straight rails (`CartAssemblerBlockItem`), assembles/disassembles `create:contraption` (`create:mounted`) onto passing rideable/chest/furnace minecarts according to rail type and redstone power, supports rotation modes, rail swapping and sneak-wrench rail restoration | ported | dual-cart coupling, wrench pickup into `minecart_contraption` item |
| `mechanical_harvester`, `mechanical_plough` | only act while on a moving contraption: the harvester reaps mature crops (replanting one seed), sugar cane, kelp, bamboo, flowers, grass and leaves into mounted storage; the plough tills dirt/grass/path beneath its sweep into farmland and breaks non-solid blocks (snow, tracks) | ported | Farmers' Delight mushrooms |
| `mechanical_roller` | contraption actor with shared lateral `RollingMode` (tunnel pave / straight fill / wide fill) and block material filter: clears 3-block tunnels ahead and paves or fills embankments beneath from mounted storage | ported | curved train track `TrackPaverV2` paving |
| `portable_storage_interface` | stalls moving contraptions within 1–2 blocks of an unpowered facing stationary PSI and exposes the contraption's mounted item storages as an `ItemHandler` to chutes, funnels, hoppers and arms, with `psiTimeout` and comparator output | ported | |
| `portable_fluid_interface` | stalls moving contraptions within 1–2 blocks of an unpowered facing stationary PFI and exposes `PfiFluidHandler` to pipes and pumps (`psiTimeout`, comparator output) | partial | mounted fluid storage on contraptions |
| `*_seat` | a click seats the player, or the mob they lead on a leash, on a `create:seat` entity until they sneak; a mob that can sit lands sitting, a dye recolours the seat; on a moving contraption transfers existing riders onto the contraption, seats clicks via `create:contraption_interact`, syncs `create:contraption_seat_mapping`, auto-dismounts into solid blocks and re-seats on disassembly | ported | |

Aeronautics' propellers are not `create:` blocks and are not counted above; they are tracked here because the propeller bearing is a bearing. They live in `contraption/propeller.rs`, and their physics is handed to the sub-level they stand on by `world/sublevel/propeller.rs`. The physics constants are Aeronautics' server config defaults.

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `aeronautics:wooden_propeller`, `andesite_propeller`, `smart_propeller` | turned from behind (the smart one from the floor or the ceiling it hangs from), spool towards `speed × 3/10` degrees a tick and push their sub-level back along the way they face, by `1.0 × speed × 10/3` less what its own motion through the air takes and by the air pressure; their airflow pushes entities standing in it, sneaking players less; a wrench on the blades flips `reversed`; the smart one swivels with its sub-level's tilt | ported | |
| `aeronautics:propeller_bearing`, `gyroscopic_propeller_bearing` | takes the sails in front of it, glued or stuck as any contraption, into an `aeronautics:propeller_bearing_contraption` entity (2 sails or more) that turns the slower the more sails there are; thrust `sails^1.5 × speed × 10/3 × 0.2` along its facing, its airflow pushes entities; the value box picks the thrust direction; it stays assembled when its network stops, and an empty-hand click winds it down to where its sails look the same and places them back; the gyroscopic one turns its thrust with its sub-level's tilt, within 12 degrees, unless powered | ported | |

## Item logistics

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `depot` | holds one stack: a belt hands its end to it, an item entity that falls onto it lands on it and belts, funnels and arms take from it; a click from above gives the held stack and the output buffer to the player and puts a stack in the hand on it instead (not a mechanical arm); the stack slides to the middle once it is on, a comparator reads how full the depot is | ported | |
| `weighted_ejector` | kinetic catapult (2 SU, winds up along the shaft across its facing): targets `(h, v)` up to 32 blocks via `create:s_place_ejector` / `create:place_ejector`, launches held stacks and standing entities along `EntityLauncher`'s parabolic arc into chests/depots/belts (`create:trigger_ejector`, redstone hold, stack-size scroll value, comparator output) | ported | |
| `chute` | drops items from the inventory above (up to 16 at a time) into the inventory or chute below, or out into the world; lifts or pulls items when driven by a vertical encased fan; chains diagonally when placed on another chute's side, accepts belt and landed-item input, encases with an industrial iron block and cycles normal/window with the wrench | ported | |
| `smart_chute` | full-stack or filtered-amount extraction (up to / exactly), filter slot (plain item and pre-configured `create:filter`), stops when redstone-powered, connects to diagonal chutes, lifts/pulls with a vertical encased fan | ported | filter config GUI (needs modded menu types) |
| `andesite_funnel`, `brass_funnel`, `andesite_belt_funnel`, `brass_belt_funnel` | move items in and out of inventories, depots and belts (1 at a time for andesite, filtered item/amount/mode for brass), convert between regular and belt funnels preserving filters, swallow item entities, flap animation packet, redstone pause, wrench toggles mode/shape | ported | filter config GUI and attribute filters (needs modded menu types) |
| `andesite_tunnel`, `brass_tunnel` | sit over horizontal belts (auto-casing them) and adapt shape (`straight`/`window`/`t_left`/`t_right`/`cross`) with `create:tunnel_flap` packets; andesite tunnels split 1 item off stacks > 1 onto perpendicular side belts; brass tunnels form lateral groups with per-side filters and all 7 `SelectionMode` strategies (`Split`, `ForcedSplit`, `RoundRobin`, `ForcedRoundRobin`, `PreferNearest`, `Randomize`, `Synchronize`) | ported | |
| `creative_crate`, `item_vault`, `item_hatch` | `item_vault` forms horizontal multiblocks up to 3x3x9 sharing 20 slots per block (comparator output, slice multi-place, wrench split/rotate, re-forms on break); `creative_crate` supplies infinite stacks of its filter item and voids inserts; `item_hatch` deposits the held stack or (while sneaking) backpack into the inventory behind it with a filter slot and timed flap | ported | |
| `*_table_cloth` | 16 dyed + andesite/brass/copper covers: lazily create `create:table_cloth` BE (`entity=true`, `create:remove_te` on empty) to display up to 4 items (`Items`/`Facing` NBT, `create:shop_update`) and carry stock-keeper shop price tags (`RequestData`/`OwnerUUID`) | ported | |
| `packager` | packs up to 9 stacks from the attached inventory into cardboard packages on redstone pulse (addressed from adjacent signs) or from stock-network orders (carrying `create:package_order_data` fragments and `order_context`), switches into stock-linked mode (`linked=true`) when a stock link mounts on it, wakes a frogport above when done, unpacks incoming packages back into the inventory, and outputs comparator signal | ported | |
| `repackager` | passes incoming packages unopened into the inventory behind it, collects fragmented packages of a stock order across links until every fragment is present, merges and splits them (by `ordered_stacks` or recipe patterns) into consolidated 9-slot packages on activation, and forwards plain packages | ported | |
| `package_frogport` | attaches to chain conveyors (`create:s_place_package_port` / `create:place_package_port`), opens its 18-slot `PackagePortMenu` via `neoforge:advanced_open_screen`, configures address filter / accept toggle (`create:package_port_configuration`), launches outgoing packages onto chains and catches matching glob-addressed packages, pushes/pulls with inventories and packagers below, goggles and comparator output | ported | |
| `stock_link` | tunes in hand to another stock link or stock ticker (`BlockEntityData` `Freq`), clears tuning on air right-click, binds its packager into a stock network (deduplicating links on the same container or item vault, sorted by redstone priority, disabled at power 15), persists network ownership/locks in `data/create_logistics.dat`, broadcasts Wi-Fi pulse packets (`create:packager_link_effect`) | ported | |
| `stock_ticker` | joins a stock network, detects a living stock keeper seated on an adjacent Create seat (same level or one below) or a blaze burner behind it, opens `create:stock_keeper_category` on block click (filter proxy slot, ghost submit, category edit/refund) and `create:stock_keeper_request` on right-clicking the seated keeper mob or blaze burner, responds with chunked stock snapshots (`create:logistics_stock_response`), broadcasts player orders (`create:logistics_package_request`), locks/unlocks networks (`create:lock_stock_keeper`) and stores per-player hidden categories (`create:stock_keeper_hide_category`) | ported | shopping lists |
| `*_postbox`, `redstone_requester`, `factory_gauge` | 16 dyed postboxes open the shared 18-slot `PackagePortMenu`, toggle `open` while viewed, accept outgoing / supply matching incoming packages, and link to train stations; `redstone_requester` opens its 9-slot ghost requester menu (`create:configure_redstone_requester`, `create:clear_container`), broadcasts stock orders on redstone rising edge (`create:redstone_requester_effect`) and outputs comparator signal; `factory_gauge` holds 4 quadrant panels (`create:configure_factory_panel`, `create:connect_factory_panel`, `create:factory_panel_effect`), monitors stock levels, restocks packagers, dispatches recipe requests and powers redstone when satisfied | ported | train station mail handoff (needs trains) |

## Fluids

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `fluid_pipe`, `encased_fluid_pipe`, `glass_fluid_pipe` | auto-connect to adjacent pipes and fluid handlers, carry visual `Pressure`/`Flow` NBT for client rendering, copper-casing encasing and wrench glass/copper/encased conversion | ported | |
| `mechanical_pump`, `smart_fluid_pipe`, `fluid_valve` | `mechanical_pump` (4 SU, small cogwheel about pipe axis) moves fluid at `max(1, floor(speed / 2))` mB/t across up to 16 pipe blocks with even target splitting and open-ended pipe draining/filling (world sources, cauldrons, infinite 2x2 water, lava-fluid stone reactions); `smart_fluid_pipe` filters traversed pipes by fluid/bucket filter; `fluid_valve` (`DirectionalAxisKineticBlock`) opens/closes `enabled` kinetically via `Pointer` | ported | |
| `fluid_tank`, `creative_fluid_tank` | form 1x1, 2x2 and 3x3 vertical multiblocks up to 32 high (8,000 mB/block), toggle windows with wrench, run `BoilerData` (sliding-window water supply, active/passive heat from blaze burners and passive heaters, engine/whistle counts and efficiency); creative tank supplies infinite fluid and voids fills | ported | |
| `hose_pulley` | kinetic pulley (4 SU, shaft clockwise, pipe counter-clockwise) lowers a hose up to 128 blocks, drains highest/farthest fluid blocks (10,000-block infinite threshold for water/lava) and deposits into lowest/closest basin spaces | ported | |
| `item_drain`, `spout` | `item_drain` (1,500 mB extract-only tank) accepts buckets, bottles and `create:emptying` items from hand, belts or handlers and ejects empty containers; `spout` (1,000 mB tank, `BeltProcessor`) fills items on belts/depots via `create:filling` recipes (decoded with NeoForge `FluidIngredient` tags/stacks) or bucket/bottle fallbacks and spouts world blocks (dirt→mud, cauldrons) | ported | |
| `honey`, `chocolate` | fluid blocks (`create:honey`, `create:chocolate`) with lava-contact limestone/scoria reactions and `create:honey_bucket` / `create:chocolate_bucket` item placement | ported | |

## Redstone and displays

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `analog_lever` | a lever with 0 to 15: a click steps it up, sneaking down, and the output follows 15 ticks after the last change | ported | |
| `rose_quartz_lamp` | lights up when powered; of a cluster the lamp powered last keeps the signal until another one is powered, and a comparator reads the distance to the lit lamp | ported | |
| `pulse_repeater`, `pulse_extender`, `pulse_timer`, `powered_latch`, `powered_toggle_latch` | brass diodes: the repeater gives a 2-tick pulse, the extender holds the signal for the interval, the timer pulses on its own every interval (set on the value box in ticks, seconds or minutes); the latches follow their back and side input, or flip on each pulse | ported | |
| `redstone_link`, `lectern_controller` | wireless 2-slot item+color frequency network (256-block range, transmitter/receiver toggle, `Transmitter`/`Receive`/`Transmit`/`FrequencyFirst`/`FrequencyLast` NBT); `create:linked_controller` (`create:linked_controller_items`, 48-slot menu, `create:linked_controller_input`/`bind`/`use_lectern`) and `lectern_controller` placement on vanilla lecterns with 30-tick manual hold timeout | ported | |
| `content_observer`, `stockpile_switch` | `content_observer` watches blocks, belts, chain conveyors, item/fluid handlers and funnel transfers with filter slot; `stockpile_switch` polls item/fluid storage fill every 10 ticks with `level` 0..5, hysteresis, 2-tick delayed redstone output and `create:configure_stockswitch` | ported | |
| `nixie_tube`, `*_nixie_tube`, `display_link`, `display_board` | 16 dyed Nixie tubes walk rows for name-tag/clipboard text, dye recolouring and redstone 00..15 display; `display_link` (`create:click_to_link_data`, 64-block range, `create:configure_data_gatherer`, bulb pulse) feeds `display_board`, `nixie_tube`, vanilla signs and lecterns from speed/stress/clock/stopwatch/redstone/nixie/stockpile/observer/boiler/item sources; `display_board` (small cogwheel, 0 SU, min 30 RPM) forms rectangular multiblocks up to 32x32 with glow ink, dye, name-tag/clipboard lines and `Display<j>` NBT | ported | |
| `placard` | holds an item, powers redstone for 20 ticks when clicked with a matching item, and returns the item on left-click | ported | |
| `controller_rail` | straight/ascending rail with 15-block linear power interpolation (`calculate_rail_power`), wrench rotation, comparator output and proportional minecart speed/braking in `MinecartEntity` | ported | |
| `redstone_contact` | gives 15 to every side but the one it faces while face to face with another contact; placed or wrenched into a column an elevator runs on, it becomes that column's `elevator_contact`; a wrench turns it, sneaking takes it | ported | |
| `desk_bell`, `peculiar_bell`, `haunted_bell` | `desk_bell` pulses redstone 15 for 20 ticks (`Ding` client NBT); `peculiar_bell` converts to `haunted_bell` (`create:cursed_bell` BE) over `soul_fire`/`soul_campfire`; `haunted_bell` broadcasts `create:soul_pulse` (distance 10 on ring with 65-tick recharge, distance 3 every 8 ticks when held) | ported | |

## Processing

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `basin` | 9 input + 9 output slots (`BasinInventory` unique-slot rules), 2 input + 2 output 1,000 mB fluid tanks (`InputTanks`/`OutputTanks`, bucket/bottle hand use, fluid recipe matching & outputs), recipe filter slot, comparator output, direct belt/drop input, wrenchable horizontal spoutput onto adjacent-below inventories/depots/belts, and heat reading from below | ported | |
| `blaze_burner`, `lit_blaze_burner` | `empty_blaze_burner` places `blaze=none` (lit by flint and steel into `lit_blaze_burner`, extinguished by shovel, soul sand/soil switches flame to soul) or captures blazes/blaze spawners into `blaze_burner` (`blaze=smouldering`); accepts furnace fuels (kindled/fading), `blaze_cake` (seething) and `creative_blaze_cake`, goggles, comparator output, mechanical arm feeding, and serves as a stock ticker keeper | ported | |

## Utility blocks

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `copycat_step`, `copycat_panel`, `copycat_base`, `copycat_bars` | take a solid block material on right-click (`CopycatBlockEntity`), sync `Material`/`Item` NBT, return material on wrench or break | ported | orientation cycling |
| `andesite_door`, `brass_door`, `copper_door`, `train_door`, `framed_glass_door`, `train_trapdoor`, `framed_glass_trapdoor` | sliding doors (double-door sync, redstone, `visible` animation toggle via `SlidingDoorBlockEntity`) and train/framed-glass trapdoors | ported | |
| `metal_girder` | connects horizontal/vertical arms to neighbors, encases shafts into `metal_girder_encased_shaft`, and toggles arms with the wrench | ported | |
| `*_toolbox` | 16 dyed toolboxes (`create:toolbox` BE & 68-slot menu): 8 compartments × 4 stacks with per-compartment filters, stack settling, dye recolouring, comparator output, `create:toolbox_equip` / `create:toolbox_dispose_all` and in-range hotbar replenishment | ported | `create:persistent_data` client sync |
| `copper_backtank`, `netherite_backtank` | kinetic air tank (4 SU, shaft up, `create:banktank_air` component): charges 1..5 air by speed up to `900 + 300*lvl`, comparator output, right-click quick-equip to chest, and underwater air supply while wearing a diving helmet | ported | netherite diving lava immunity |
| `clipboard` | `create:clipboard` BE with `create:clipboard_content` data component, `written` blockstate, `LastEdit` client sync and `create:clipboard_edit` with `click_event` sanitization | ported | block-to-block settings copy/paste |
| `schematicannon`, `schematic_table` | `schematic_table` (38-slot menu) handles path-safe chunked `.nbt` uploads (`create:upload_schematic`, 256 KB cap, 10-file eviction), `create:instant_schematic` world capture into GZIP `StructureTemplate`, `create:sync_schematic` and creative `create:place_schematic`; `schematicannon` (41-slot menu) stores `Options`/`Inventory`/`RemainingFuel`, consumes gunpowder and handles `create:configure_schematicannon` | ported | survival cannon block-by-block flying-block printer |

## Trains

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `track`, `fake_track` | all 19 `TrackShape`s (straight, diagonal, slope, overlay crossings) and curved `BezierConnection` endpoints (`turn=true` lazy BE, `create:remove_te` on clear); two-click `TrackBlockItem` placement (`create:track_connecting_from`/`track_extend_curve`), `create:place_curved_track`/`destroy_curved_track`/`select_curved_track`, `TrackGraph` propagation synced via `create:sync_rail_graph`/`track_graph_roll_call`/`track_graph_request` and persisted in `data/create_tracks.dat`; `fake_track` marks curved cells with `keepAlive` decay | ported | |
| `track_station`, `track_signal`, `track_observer` | `TrackTargetingBlockItem` two-click track binding (`TargetTrack`/`Ortho`/`TargetDirection`/`Bezier` NBT); `track_station` registers `GlobalStation`, toggles `assembling` (`create:configure_station`, `create:c_configure_train`/`s_configure_train`), places/cycles bogeys with `railway_casing`, assembles/disassembles `create:carriage_contraption` trains (`create:add_train`/`remove_train`, NeoForge `create:carriage_data` slot 12), outputs comparator signal and tracks linked postboxes; `track_signal` registers `SignalBoundary` + `create:sync_edge_group`, toggles entry/cross with wrench, forced-red redstone input and comparator output; `track_observer` registers `TrackObserver` with filter slot and emits redstone 15 when a train passes | ported | automated schedule navigation & station mail transfer |
| `small_bogey`, `large_bogey`, `controls` | `small_bogey`/`large_bogey` (`create:bogey` BE, `BogeyData` NBT, wrench size cycle); `controls` interactive on `create:carriage_contraption` (`create:contraption_interact`, `create:controls_input`/`controls_abort`, `create:c_train_hud`/`s_train_hud`, `create:c_train_honk`/`s_train_honk`, `create:relocate_train`, `create:configure_schedule`, `create:train_map_request`) | ported | |

## Sails

| Blocks | What it does | Status | Needs |
|:--|:--|:--|:--|
| `*_sail` | Create's canvas: faces the way opposite to where the player looks when placed (of all six directions, so looking down lays it flat), a sail in hand continues the one used, the wrench turns it, a dye recolours it (on to its plane), shears take the canvas off, it bounces; on a sub-level it is a lift surface (`world/sublevel/aero.rs`) | ported | |
| `sail_frame` | the frame: placed, continued and turned like a sail, and shears on it go on to the canvas about it | ported | |

## Decoration and materials

| Blocks | Status |
|:--|:--|
| `andesite_casing`, `brass_casing`, `copper_casing`, `shadow_steel_casing`, `refined_radiance_casing`, `railway_casing` | static |
| `*_window`, `*_window_pane`, `framed_glass`, `framed_glass_pane`, `horizontal_framed_glass`, `horizontal_framed_glass_pane`, `vertical_framed_glass`, `vertical_framed_glass_pane`, `tiled_glass`, `tiled_glass_pane` | static |
| `asurine`, `crimsite`, `limestone`, `ochrum`, `scoria`, `scorchia`, `veridium`, `*_pillar`, `cut_*`, `polished_cut_*`, `small_*_bricks`, `small_*_brick_slab`, `small_*_brick_stairs`, `small_*_brick_wall`, `layered_*` | static |
| `copper_shingles`, `copper_shingle_slab`, `copper_shingle_stairs`, `copper_tiles`, `copper_tile_slab`, `copper_tile_stairs`, `exposed_copper_*`, `weathered_copper_*`, `oxidized_copper_*`, `waxed_*` | static |
| `zinc_ore`, `deepslate_zinc_ore`, `raw_zinc_block`, `zinc_block`, `andesite_alloy_block`, `industrial_iron_block`, `weathered_iron_block`, `brass_block`, `rose_quartz_block`, `rose_quartz_tiles`, `small_rose_quartz_tiles`, `experience_block`, `cardboard_block`, `bound_cardboard_block` | static |
| `andesite_bars`, `brass_bars`, `copper_bars`, `*_window_pane`, `*_glass_pane` | ported (connects to neighbors) |
| `andesite_ladder`, `brass_ladder`, `copper_ladder` | ported (wall/hanging survival + click-to-extend) |
| `andesite_scaffolding`, `brass_scaffolding`, `copper_scaffolding` | ported (unlimited distance + `bottom` state) |
| `wooden_bracket`, `metal_bracket` | ported (attaches to shafts/cogwheels via `Bracket` NBT) |
| `cardboard_block`, `bound_cardboard_block` | ported (horizontal `axis` placement) |
| `*_slab`, `*_stairs`, `*_wall`, `*_pillar` (214 palette variants) | ported (placement, combining, corner shapes, wall/pillar connectivity) |

## Order to port them in

1. The rest of the rotational networks, which only need what is there: encased cogwheels, sequenced gearshift, rotation speed controller, chain drives, gauges, hand crank and valve handles.
2. Generators that read the world: water wheels, steam engine with flywheel and powered shaft.
3. Kinetic actors: deployer, encased fan and nozzle.
5. Belts and item logistics, then fluids, then processing.
6. Contraptions, trains and schematics last: each is a system of its own.

## Items that act on blocks

`create:wrench` turns any block by its facing or axis and picks it up when sneaking (`mods/create/wrench.rs`); `create:super_glue` makes a box of blocks an assembly takes along whole (`mods/create/super_glue.rs`); `create:extendo_grip` lengthens the reach of the handles. The `create:brittle` block tag is read by the sub-level assembly (`world/sublevel/attachment.rs`).
