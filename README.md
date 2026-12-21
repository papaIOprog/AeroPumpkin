<div align="center">

<img src="assets/branding/aeropumpkin-logo.png" alt="" width="136">

# AeroPumpkin

**A Minecraft server written in Rust, for Java Edition 1.21.1 and the Create mod ecosystem.**

A fork of [Pumpkin](https://github.com/Pumpkin-MC/Pumpkin) that stays on the version Create settled on and runs Create, Create: Aeronautics and Simulated natively on the server.

[![Minecraft](https://img.shields.io/badge/Minecraft-1.21.1%20%C2%B7%20protocol%20767-62b47a)](https://minecraft.wiki/w/Java_Edition_1.21.1)
[![Create](https://img.shields.io/badge/Create-6.0.10-e8a53a)](docs/create-blocks.md)
[![Rust](https://img.shields.io/badge/Rust-1.96%2B-000000?logo=rust)](Cargo.toml)
[![License](https://img.shields.io/badge/License-GPL--3.0-yellow.svg)](LICENSE)
[![CI](https://github.com/papaIOprog/AeroPumpkin/actions/workflows/rust.yml/badge.svg)](https://github.com/papaIOprog/AeroPumpkin/actions/workflows/rust.yml)
[![fork of Pumpkin](https://img.shields.io/badge/fork%20of-Pumpkin-e36d29)](https://github.com/Pumpkin-MC/Pumpkin)
[![last commit](https://img.shields.io/github/last-commit/papaIOprog/AeroPumpkin)](https://github.com/papaIOprog/AeroPumpkin/commits/main)

[Features](#features) · [Status](#status) · [Modded clients](#modded-clients) · [Running](#running) · [Documentation](#documentation) · [Upstream](#upstream) · [License](#license--attribution)

<img src="assets/branding/aeropumpkin-banner.png" alt="A pumpkin airship flying over a voxel landscape with a brass windmill" width="896">

</div>

## What is AeroPumpkin?

AeroPumpkin is [Pumpkin](https://github.com/Pumpkin-MC/Pumpkin), the Rust Minecraft server, pointed at one target: the Create mod ecosystem on Java Edition **1.21.1 (protocol 767)**. Upstream Pumpkin tracks the newest Minecraft version. This fork stays on the one Create and its addons settled on, keeps a vanilla 1.21.1 base that the official client and server both accept, and implements the mods' gameplay natively on the server instead of emulating a NeoForge server.

A NeoForge 1.21.1 client with Create joins like any other client. The server learns the pack's blocks, items and recipes from a registry dump of that client, and Pumpkin's own code makes them work: cogwheels turn, contraptions assemble and move, belts carry items, trains run, airships fly, and the physics runs in Rust every tick. The clients render it all with the mods' own code. Worlds are saved in vanilla's format with Create's data files alongside, so the same world opens in NeoForge and in AeroPumpkin.

Everything that makes Pumpkin fast is inherited: the multi-threaded tick, async networking, Rayon-backed chunk generation and lighting, and the Wasm and native plugin APIs.

## Features

| Vanilla 1.21.1, end to end | Create, natively on the server |
|:--|:--|
| Generation, lighting, liquids, redstone, survival gameplay, villagers and trades, and a protocol and save format the official server accepts. | Rotational networks, generators, contraptions, item logistics, fluids, redstone and displays, trains and sails. Every one of the 514 blocks that do something in the mod do it on the server too, two of them partly. |

| Create: Aeronautics | Simulated |
|:--|:--|
| Balloons, heaters, propellers and levitite: airships fly with real physics on the server, and players ride them. | Sub-levels, springs, sensors, the redstone magnet and docking connectors: the physics Aeronautics builds on, for your own contraptions too. |

## Status

AeroPumpkin is under heavy development. The vanilla 1.21.1 base is playable end to end today, and the Create ports are verified in game with real 1.21.1 clients and headless bots.

**Vanilla 1.21.1**

- Full Java protocol: status and ping, encryption, compression
- World generation, loading and saving in all three dimensions, in the Vanilla, Linear and Pump region formats; saves that the official 1.21.1 server loads cleanly
- Lighting, liquid physics, scheduled ticks and redstone that survive chunk unloads and reloads
- Survival gameplay: movement, inventories, containers, combat, hunger, experience, eating, off-hand, enchanting
- Recipe book sync and recipe-unlock advancements
- Villagers and wandering traders with working trades
- Mobs and animals (W.I.P towards full parity), including taming and mount inventories for horses, donkeys and llamas; bosses (W.I.P), entity effects, entity saving
- Advancements (W.I.P); tab-list, scoreboard, bossbar
- Plugins (Wasm and native), commands, permissions, translations
- Query, MSMP, and the BungeeCord, BungeeGuard and Velocity proxies

**Create ecosystem**

Counts are the blocks of the pack's dump. What each block does is in the docs under [Documentation](#documentation).

| Mod | Blocks | Ported | Partial | Inert | Static |
|:--|--:|--:|--:|--:|--:|
| [Create](docs/create-blocks.md) 6.0.10 | 643 | 512 | 2 | 0 | 129 |
| [Create: Aeronautics](docs/aeronautics-blocks.md) | 43 | 42 | 0 | 1 | 0 |
| [Simulated](docs/simulated-blocks.md) | 95 | 93 | 0 | 2 | 0 |

*Static* means decoration with nothing to port. *Inert* means the block exists but does nothing yet.

What is left:

- Vanilla: mob parity (natural spawning in the End, the dragon fight) and a few command-parser edge cases
- Create: mounted fluid storage on contraptions, stabilized sub-contraptions, automated train schedule navigation and station mail transfer; stress values are constants until the dump tool writes Create's per-block values
- Aeronautics: the mounted potato cannon, which waits for Create's potato cannon
- Simulated: the rope connector and rope winch, the contraption diagram, the plunger launcher and the rope coupling
- Offroad: its three blocks and its bore head contraption

## Modded clients

1. Dump the registries of the pack your players join with, using [`tools/pumpkin-registry-dump`](tools/pumpkin-registry-dump/README.md): a small NeoForge 1.21.1 mod, or a KubeJS script, that writes `pumpkin-registry.json` once a singleplayer world is opened. Use exactly the mods the players will have; a different pack has different ids.
2. Copy the file next to `pumpkin.toml` and point the server at it. Every port is on unless you switch it off:

   ```toml
   [mods]
   profile = "pumpkin-registry.json"

   [mods.create]
   enabled = true

   [mods.aeronautics]
   enabled = true

   [mods.simulated]
   enabled = true
   ```

3. Start the server. The `Mods:` line in the log shows how many blocks, items and entity types the profile added and which ports are on.
4. Join with the same pack. The mods' recipes are synced for JEI and the recipe book.

## Running

There are no prebuilt binaries yet; build from source or use the Docker image.

**From source.** You need a recent stable Rust toolchain. The server writes its configuration and world files into the working directory, so start it from its own folder:

```bash
git clone https://github.com/papaIOprog/AeroPumpkin.git
mkdir server && cd server
cargo run --manifest-path ../AeroPumpkin/Cargo.toml --release -p pumpkin
```

The release profile uses fat LTO and takes a while to compile. Without `--release` the build is much faster and fine for a first look.

**Docker.** `docker compose up -d --build` builds the image from the `Dockerfile` and keeps the world in `./data`.

**Nix and Pterodactyl.** A `flake.nix` and a Pterodactyl egg (`egg-pumpkin.json`) are in the repository as well.

The binary and crate names are still `pumpkin`. Once the log shows the "done" line, connect with a 1.21.1 client on port 25565.

## Documentation

| | |
|:--|:--|
| [Create blocks](docs/create-blocks.md) | every `create:` block and what it does on the server |
| [Create: Aeronautics blocks](docs/aeronautics-blocks.md) | every `aeronautics:` block |
| [Simulated blocks](docs/simulated-blocks.md) | every `simulated:` block |
| [Registry dump](tools/pumpkin-registry-dump/README.md) | how to profile a modded client for the server |
| [AGENTS.md](AGENTS.md) | how the code is laid out, how to port against vanilla, and the rules for coding agents |

Upstream's documentation at <https://pumpkinmc.org/> covers configuration and plugins in detail. It is written for newer Minecraft versions, so protocol details differ here.

## Upstream

AeroPumpkin is a fork of [Pumpkin](https://github.com/Pumpkin-MC/Pumpkin) and follows it closely. Fixes that are not specific to this fork's goals are meant to go upstream.

- **Upstream source**: <https://github.com/Pumpkin-MC/Pumpkin>
- **Community**: [Pumpkin's Discord](https://discord.gg/wT8XjrjKkf) for everything Pumpkin; this fork's issue tracker for AeroPumpkin-specific bugs and progress

Contributions are welcome. For code contributions, read [CONTRIBUTING.md](CONTRIBUTING.md) and [AGENTS.md](AGENTS.md) first.

## License & attribution

- **AeroPumpkin**, like the Pumpkin server it forks, is licensed under the [GNU General Public License v3.0](LICENSE).
- **Plugin API** (`pumpkin-plugin-api` and `pumpkin-plugin-wit`): MIT OR Apache-2.0, see the license files in `crates/pumpkin-plugin-api/`.
- **Third-party assets and data**: the Minecraft assets and protocol data under `assets/` are subject to their respective licenses; see [assets/NOTICE.md](assets/NOTICE.md).

The illustrations in `assets/branding/` were generated with Nano Banana; the prompts are next to them.

AeroPumpkin is not an official Minecraft product, nor approved by or associated with Mojang or Microsoft. Create, Create: Aeronautics and Simulated are their own teams' projects, and this server is not affiliated with them.
