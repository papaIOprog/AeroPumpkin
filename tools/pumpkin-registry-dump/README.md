# Pumpkin registry dump

A profile of a modded client for the Pumpkin server: every built-in registry
with its numeric ids, every block state with its properties, shapes and
light, the items, the entity types, the block, entity and item tags, the
server config files of the pack, Create's processing recipes and every
recipe the mods add or override, in the form the game itself sends them to
clients. Pumpkin reads it as its picture of the clients that join
(`[mods] profile = "..."` in `pumpkin.toml`), so it can name the mods'
blocks and items by the ids the clients use, and sync the mods' recipes to
them for JEI and the recipe book.

Tags only exist once a world's data packs are loaded, so both ways
run inside a world. Dump with exactly the mods the players join with; a
client with other mods has different ids.

## The mod

`mod/` is a small NeoForge 1.21.1 mod that runs with any pack.

1. Build it with `gradle build` in `mod/` (JDK 21). Create's jar goes in
   `mod/libs/create.jar` (or `-PcreateJar=<path>`): it is only needed to
   compile, the dump reads Create's recipes and every other modded recipe
   from the running game. The jar lands in
   `mod/build/libs/pumpkin_registry_dump-<version>.jar`; 1.2.0 and later
   write the recipes, so re-dump with it when JEI shows none.
2. Drop the jar into `<instance>/mods/`. It registers no network channels,
   so the client still joins any server it joined before.
3. Start the game and open (or create) any singleplayer world once. The log
   says `wrote <instance>/pumpkin-registry.json`.
4. Copy the file next to Pumpkin's `pumpkin.toml` and point `[mods] profile`
   at it.

## The KubeJS script

`pumpkin_registry_dump.js` writes the same file for a pack that already has
KubeJS with Rhino, minus the processing recipes: copy it to
`<instance>/kubejs/client_scripts/`, join any singleplayer world once, and
find the file in `<instance>/local/kubejs/export/pumpkin-registry.json`.
