package dev.pumpkinmc.registrydump;

import com.google.gson.Gson;
import com.google.gson.GsonBuilder;
import com.google.gson.JsonArray;
import com.google.gson.JsonElement;
import com.google.gson.JsonNull;
import com.google.gson.JsonObject;
import com.google.gson.JsonPrimitive;
import com.mojang.serialization.JsonOps;
import com.simibubi.create.content.processing.recipe.ProcessingOutput;
import com.simibubi.create.content.processing.recipe.ProcessingRecipe;
import io.netty.buffer.Unpooled;
import net.minecraft.SharedConstants;
import net.minecraft.core.BlockPos;
import net.minecraft.core.Direction;
import net.minecraft.core.Holder;
import net.minecraft.core.IdMap;
import net.minecraft.core.Registry;
import net.minecraft.core.component.DataComponents;
import net.minecraft.core.registries.BuiltInRegistries;
import net.minecraft.network.RegistryFriendlyByteBuf;
import net.minecraft.resources.ResourceKey;
import net.minecraft.resources.ResourceLocation;
import net.minecraft.server.MinecraftServer;
import net.minecraft.sounds.SoundEvent;
import net.minecraft.world.entity.EntityDimensions;
import net.minecraft.world.entity.EntityType;
import net.minecraft.world.item.Item;
import net.minecraft.world.item.ItemStack;
import net.minecraft.world.item.crafting.Ingredient;
import net.minecraft.world.item.crafting.Recipe;
import net.minecraft.world.item.crafting.RecipeHolder;
import net.minecraft.world.item.crafting.RecipeManager;
import net.minecraft.world.item.crafting.RecipeSerializer;
import net.minecraft.world.item.crafting.RecipeType;
import net.minecraft.world.level.EmptyBlockGetter;
import net.minecraft.world.level.block.Block;
import net.minecraft.world.level.block.Blocks;
import net.minecraft.world.level.block.FireBlock;
import net.minecraft.world.level.block.EntityBlock;
import net.minecraft.world.level.block.SoundType;
import net.minecraft.world.level.block.SupportType;
import net.minecraft.world.level.block.entity.BlockEntity;
import net.minecraft.world.level.block.entity.BlockEntityType;
import net.minecraft.world.level.block.state.BlockState;
import net.minecraft.world.level.block.state.properties.Property;
import net.minecraft.world.level.material.PushReaction;
import net.minecraft.world.phys.AABB;
import net.minecraft.world.phys.shapes.VoxelShape;
import net.neoforged.fml.ModList;
import net.neoforged.fml.common.Mod;
import net.neoforged.fml.config.ModConfig;
import net.neoforged.fml.config.ModConfigs;
import net.neoforged.fml.loading.FMLPaths;
import net.neoforged.neoforge.common.NeoForge;
import net.neoforged.neoforge.event.server.ServerStartedEvent;
import org.slf4j.Logger;
import org.slf4j.LoggerFactory;

import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Base64;
import java.util.Collection;
import java.util.Comparator;
import java.util.List;
import java.util.Map;

/**
 * Writes the registry dump a Pumpkin server reads as its picture of this
 * client's mods: {@code pumpkin-registry.json} next to the game directory,
 * once the first world has started (tags only exist once a world's data
 * packs are loaded). Registers nothing on the network, so it changes
 * nothing about which servers the client can join.
 */
@Mod(PumpkinRegistryDump.MODID)
public final class PumpkinRegistryDump {
    public static final String MODID = "pumpkin_registry_dump";
    /** The layout the Pumpkin server reads; bump it with the file's shape. */
    private static final int FORMAT = 4;
    private static final String FILE_NAME = "pumpkin-registry.json";
    private static final Logger LOG = LoggerFactory.getLogger("PumpkinRegistryDump");
    private static final Gson GSON = new GsonBuilder().setPrettyPrinting().create();

    private static boolean written;

    public PumpkinRegistryDump() {
        // The server's life cycle lives on the game bus, not the mod bus.
        NeoForge.EVENT_BUS.addListener(PumpkinRegistryDump::serverStarted);
    }

    private static void serverStarted(ServerStartedEvent event) {
        if (written) {
            return;
        }
        written = true;
        long started = System.currentTimeMillis();
        try {
            Path path = FMLPaths.GAMEDIR.get().resolve(FILE_NAME);
            Files.writeString(path, GSON.toJson(dump(event.getServer())), StandardCharsets.UTF_8);
            LOG.info("wrote {} in {} ms", path, System.currentTimeMillis() - started);
        } catch (Exception e) {
            LOG.error("could not write the registry dump", e);
        }
    }

    private static JsonElement dump(MinecraftServer server) {
        JsonObject dump = new JsonObject();
        dump.addProperty("format", FORMAT);
        JsonObject game = new JsonObject();
        game.addProperty("version", SharedConstants.getCurrentVersion().getId());
        dump.add("game", game);

        // Every built-in registry, its entries and ids.
        JsonObject registries = new JsonObject();
        for (var entry : BuiltInRegistries.REGISTRY.entrySet()) {
            JsonObject registry = new JsonObject();
            registry.addProperty("sync", entry.getValue().doesSync());
            registry.add("entries", entries(entry.getValue()));
            registries.add(entry.getKey().location().toString(), registry);
        }
        dump.add("registries", registries);

        JsonObject blocks = new JsonObject();
        JsonObject items = new JsonObject();
        JsonObject entities = new JsonObject();
        for (Map.Entry<ResourceKey<Item>, Item> held : BuiltInRegistries.ITEM.entrySet()) {
            JsonObject item = new JsonObject();
            item.addProperty("maxStack", held.getValue().getDefaultMaxStackSize());
            Integer maxDamage = held.getValue().components().get(DataComponents.MAX_DAMAGE);
            item.add("maxDamage", maxDamage == null ? JsonNull.INSTANCE : new JsonPrimitive(maxDamage));
            items.add(held.getKey().location().toString(), item);
        }
        for (Map.Entry<ResourceKey<EntityType<?>>, EntityType<?>> held :
            BuiltInRegistries.ENTITY_TYPE.entrySet()) {
            EntityType<?> type = held.getValue();
            EntityDimensions size = type.getDimensions();
            JsonObject entity = new JsonObject();
            entity.addProperty("width", size.width());
            entity.addProperty("height", size.height());
            entity.addProperty("eye", size.eyeHeight());
            entity.addProperty("tracking", type.clientTrackingRange());
            entity.addProperty("interval", type.updateInterval());
            entity.addProperty("fireImmune", type.fireImmune());
            entity.addProperty("summon", type.canSummon());
            entity.addProperty("category", type.getCategory().getName());
            entities.add(held.getKey().location().toString(), entity);
        }

        // Every block state, in state id order, under its block.
        IdMap<BlockState> states = Block.BLOCK_STATE_REGISTRY;
        for (int id = 0; id < states.size(); id++) {
            BlockState state = states.byId(id);
            Block block = state.getBlock();
            String name = BuiltInRegistries.BLOCK.getKey(block).toString();
            JsonObject blockFacts = blocks.has(name) ? blocks.getAsJsonObject(name) : null;
            if (blockFacts == null) {
                blockFacts = new JsonObject();
                blockFacts.addProperty("base", id);
                blockFacts.addProperty("default", states.getId(block.defaultBlockState()));
                blockFacts.add("blockEntity", blockEntity(block, state));
                blockFacts.addProperty("resistance", block.getExplosionResistance());
                blockFacts.add("states", new JsonArray());
                blocks.add(name, blockFacts);
            }
            JsonObject facts;
            try {
                facts = facts(state);
            } catch (Exception e) {
                // One odd block must not cost the dump: its properties still go in.
                LOG.warn("could not read every fact of {}", name, e);
                facts = new JsonObject();
                facts.add("props", properties(state));
            }
            blockFacts.getAsJsonArray("states").add(facts);
        }
        dump.add("blocks", blocks);
        dump.add("items", items);
        dump.add("entities", entities);

        // The tags of blocks, entity types and items, without vanilla's own
        // (the server has those): the tag's id and the ids of its entries.
        JsonObject tags = new JsonObject();
        tags.add("block", tags(BuiltInRegistries.BLOCK));
        tags.add("entity_type", tags(BuiltInRegistries.ENTITY_TYPE));
        tags.add("item", tags(BuiltInRegistries.ITEM));
        dump.add("tags", tags);

        // The SERVER config files of this pack: a modded client keeps a
        // server config unloaded until the server sends its file.
        JsonArray serverConfigs = new JsonArray();
        for (ModConfig config : ModConfigs.getConfigSet(ModConfig.Type.SERVER)) {
            serverConfigs.add(config.getFileName());
        }
        dump.add("serverConfigs", serverConfigs);

        // Create's processing recipes, the way its machines take them: the
        // game generates them at run time, so they exist only here.
        dump.add("processing", processing(server.getRecipeManager()));

        // Every recipe the mods add or override, in the recipe manager's
        // order: vanilla's serializers as their JSON, which the server runs,
        // and any other serializer as the bytes the game itself sends it to
        // clients with, which the server passes on unchanged.
        dump.add("recipes", recipes(server));
        return dump;
    }

    /** The first serializer id past vanilla's: a recipe whose serializer
     * ids from here is a mod's, as is one a mod registered under its own
     * namespace. */
    private static final int VANILLA_RECIPE_SERIALIZERS = 23;

    /** The mods' recipes, in the manager's order: `{id, serializer, json}`
     * for a vanilla serializer, `{id, serializer, bytes}` (base64 of
     * `RecipeHolder.STREAM_CODEC`, the recipe id left out) otherwise. */
    private static JsonElement recipes(MinecraftServer server) {
        JsonArray recipes = new JsonArray();
        RecipeManager manager = server.getRecipeManager();
        Registry<RecipeSerializer<?>> serializers = BuiltInRegistries.RECIPE_SERIALIZER;
        RegistryFriendlyByteBuf buffer = new RegistryFriendlyByteBuf(Unpooled.buffer(), server.registryAccess());
        for (RecipeHolder<?> holder : manager.getAllRecipesFor(RecipeType.CRAFTING)) {
            write(holder, serializers, buffer, recipes);
        }
        for (RecipeType<?> type : BuiltInRegistries.RECIPE_TYPE) {
            if (type == RecipeType.CRAFTING) {
                continue;
            }
            for (RecipeHolder<?> holder : allOf(manager, type)) {
                write(holder, serializers, buffer, recipes);
            }
        }
        return recipes;
    }

    @SuppressWarnings({"rawtypes", "unchecked"})
    private static Collection<RecipeHolder<?>> allOf(RecipeManager manager, RecipeType<?> type) {
        return (Collection) manager.getAllRecipesFor((RecipeType) type);
    }

    @SuppressWarnings({"rawtypes", "unchecked"})
    private static void write(
        RecipeHolder<?> holder, Registry<RecipeSerializer<?>> serializers, RegistryFriendlyByteBuf buffer, JsonArray out
    ) {
        Recipe<?> recipe = holder.value();
        RecipeSerializer<?> serializer = recipe.getSerializer();
        ResourceLocation serializerId = serializers.getKey(serializer);
        if (serializerId == null) {
            return;
        }
        boolean vanillaSerializer = serializerId.getNamespace().equals("minecraft")
            && serializers.getId(serializer) < VANILLA_RECIPE_SERIALIZERS;
        if (vanillaSerializer && holder.id().getNamespace().equals("minecraft")) {
            return;
        }
        JsonObject json = new JsonObject();
        json.addProperty("id", holder.id().toString());
        json.addProperty("serializer", serializerId.toString());
        if (vanillaSerializer) {
            JsonElement encoded = jsonOf((RecipeSerializer) serializer, recipe);
            if (encoded == null) {
                LOG.warn("could not write recipe {}", holder.id());
                return;
            }
            json.addProperty("json", encoded.toString());
        } else {
            buffer.clear();
            encode((RecipeSerializer) serializer, buffer, recipe);
            json.addProperty("bytes", Base64.getEncoder().encodeToString(copyOfWritten(buffer)));
        }
        out.add(json);
    }

    /** The recipe as its serializer's JSON, or `null` if it has none (the
     * crafting specials, which cannot be written). */
    private static <T extends Recipe<?>> JsonElement jsonOf(RecipeSerializer<T> serializer, Recipe<?> recipe) {
        return serializer.codec().encoder().encodeStart(JsonOps.INSTANCE, (T) recipe).result().orElse(null);
    }

    private static <T extends Recipe<?>> void encode(RecipeSerializer<T> serializer, RegistryFriendlyByteBuf buffer, Recipe<?> recipe) {
        serializer.streamCodec().encode(buffer, (T) recipe);
    }

    private static byte[] copyOfWritten(RegistryFriendlyByteBuf buffer) {
        byte[] bytes = new byte[buffer.readableBytes()];
        buffer.getBytes(0, bytes);
        return bytes;
    }

    /** The processing recipes the loaded mods add, as the server reads them. */
    private static JsonElement processing(RecipeManager manager) {
        JsonArray recipes = new JsonArray();
        if (ModList.get().isLoaded("create")) {
            CreateRecipes.write(manager, recipes);
        }
        return recipes;
    }

    /** Every `ProcessingRecipe` of the running game, by recipe type in id
     * order and then in the recipe manager's order, which is the order its
     * lookups go through them: `{type, id, ingredients: [[item, ...], ...],
     * results: [{item, count, chance}, ...], time}`. Create's classes are
     * only touched once Create is loaded, so the dump works without it. */
    private static final class CreateRecipes {
        static void write(RecipeManager manager, JsonArray recipes) {
            for (RecipeType<?> type : BuiltInRegistries.RECIPE_TYPE) {
                write(manager, type, recipes);
            }
        }

        @SuppressWarnings({"rawtypes", "unchecked"})
        private static void write(RecipeManager manager, RecipeType<?> type, JsonArray recipes) {
            for (RecipeHolder<?> holder : (Collection<RecipeHolder<?>>) manager.getAllRecipesFor((RecipeType) type)) {
                if (!(holder.value() instanceof ProcessingRecipe<?, ?> recipe)) {
                    continue;
                }
                JsonObject json = new JsonObject();
                json.addProperty("type", BuiltInRegistries.RECIPE_TYPE.getKey(type).toString());
                json.addProperty("id", holder.id().toString());
                JsonArray ingredients = new JsonArray();
                for (Ingredient ingredient : recipe.getIngredients()) {
                    JsonArray items = new JsonArray();
                    for (ItemStack item : ingredient.getItems()) {
                        items.add(BuiltInRegistries.ITEM.getKey(item.getItem()).toString());
                    }
                    ingredients.add(items);
                }
                json.add("ingredients", ingredients);
                JsonArray results = new JsonArray();
                for (ProcessingOutput output : recipe.getRollableResults()) {
                    JsonObject result = new JsonObject();
                    result.addProperty("item", BuiltInRegistries.ITEM.getKey(output.getStack().getItem()).toString());
                    result.addProperty("count", output.getStack().getCount());
                    result.addProperty("chance", output.getChance());
                    results.add(result);
                }
                json.add("results", results);
                json.addProperty("time", recipe.getProcessingDuration());
                recipes.add(json);
            }
        }
    }

    /** Every entry of the registry as `[id, "namespace:path"]`, by id. */
    private static <T> JsonArray entries(Registry<T> registry) {
        List<JsonArray> entries = new ArrayList<>();
        for (Map.Entry<ResourceKey<T>, T> held : registry.entrySet()) {
            entries.add(array(registry.getId(held.getValue()), held.getKey().location().toString()));
        }
        entries.sort(Comparator.comparingInt(e -> e.get(0).getAsInt()));
        return list(entries);
    }

    /** What the server asks of one block state; `nothing` answers for the world around it. */
    private static JsonObject facts(BlockState state) {
        EmptyBlockGetter nothing = EmptyBlockGetter.INSTANCE;
        BlockPos origin = BlockPos.ZERO;
        JsonObject facts = new JsonObject();
        facts.add("props", properties(state));
        Block block = state.getBlock();
        Direction[] sides = {
            Direction.DOWN, Direction.UP, Direction.NORTH, Direction.SOUTH, Direction.WEST, Direction.EAST
        };
        facts.add("shape", boxes(state.getCollisionShape(nothing, origin)));
        facts.add("outline", boxes(state.getShape(nothing, origin)));
        facts.addProperty("light", state.getLightEmission());
        facts.addProperty("opacity", state.getLightBlock(nothing, origin));
        facts.addProperty("sky", state.propagatesSkylightDown(nothing, origin));
        facts.addProperty("solidRender", state.isSolidRender(nothing, origin));
        facts.addProperty("solid", state.isSolid());
        facts.addProperty("fullCube", state.isCollisionShapeFullBlock(nothing, origin));
        facts.addProperty("canOcclude", state.canOcclude());
        facts.addProperty("toolRequired", state.requiresCorrectToolForDrops());
        facts.addProperty("analog", state.hasAnalogOutputSignal());
        facts.add("centerSturdy", array(
            state.isFaceSturdy(nothing, origin, Direction.DOWN, SupportType.CENTER),
            state.isFaceSturdy(nothing, origin, Direction.UP, SupportType.CENTER)));
        JsonArray sturdy = new JsonArray();
        JsonArray skip = new JsonArray();
        for (Direction side : sides) {
            sturdy.add(state.isFaceSturdy(nothing, origin, side));
            skip.add(state.skipRendering(state, side));
        }
        facts.add("sturdy", sturdy);
        facts.add("skip", skip);
        facts.addProperty("liquid", state.liquid());
        facts.addProperty("air", state.isAir());
        facts.addProperty("replaceable", state.canBeReplaced());
        facts.addProperty("randomTick", state.isRandomlyTicking());
        facts.addProperty("push", nameOf(state.getPistonPushReaction()));
        facts.addProperty("hardness", state.getDestroySpeed(nothing, origin));
        facts.addProperty("mapColor", state.getMapColor(nothing, origin).id);
        facts.addProperty("friction", block.getFriction());
        facts.addProperty("ignite", ((FireBlock) Blocks.FIRE).getIgniteOdds(state));
        facts.addProperty("burn", ((FireBlock) Blocks.FIRE).getBurnOdds(state));
        SoundType sound = state.getSoundType();
        JsonObject soundFacts = new JsonObject();
        soundFacts.addProperty("volume", sound.getVolume());
        soundFacts.addProperty("pitch", sound.getPitch());
        soundFacts.add("break", location(sound.getBreakSound()));
        soundFacts.add("step", location(sound.getStepSound()));
        soundFacts.add("place", location(sound.getPlaceSound()));
        soundFacts.add("hit", location(sound.getHitSound()));
        soundFacts.add("fall", location(sound.getFallSound()));
        facts.add("sound", soundFacts);
        return facts;
    }

    private static JsonObject properties(BlockState state) {
        JsonObject props = new JsonObject();
        for (Map.Entry<Property<?>, Comparable<?>> value : state.getValues().entrySet()) {
            props.addProperty(value.getKey().getName(), nameOf(value.getKey(), value.getValue()));
        }
        return props;
    }

    private static JsonElement blockEntity(Block block, BlockState state) {
        if (!(block instanceof EntityBlock entity)) {
            return JsonNull.INSTANCE;
        }
        try {
            BlockEntity blockEntity = entity.newBlockEntity(BlockPos.ZERO, state);
            if (blockEntity == null) {
                return JsonNull.INSTANCE;
            }
            BlockEntityType<?> type = blockEntity.getType();
            return location(BuiltInRegistries.BLOCK_ENTITY_TYPE.getKey(type));
        } catch (Exception e) {
            LOG.warn("could not tell the block entity of {}", BuiltInRegistries.BLOCK.getKey(block), e);
            return JsonNull.INSTANCE;
        }
    }

    private static <T> JsonArray tags(Registry<T> registry) {
        JsonArray tags = new JsonArray();
        registry.getTags().forEach(pair -> {
            if (pair.getFirst().location().getNamespace().equals("minecraft")) {
                return;
            }
            JsonArray ids = new JsonArray();
            pair.getSecond().stream().map(Holder::value).mapToInt(registry::getId).forEach(ids::add);
            tags.add(array(pair.getFirst().location().toString(), ids));
        });
        return tags;
    }

    private static JsonArray boxes(VoxelShape shape) {
        JsonArray boxes = new JsonArray();
        for (AABB box : shape.toAabbs()) {
            boxes.add(array(box.minX, box.minY, box.minZ, box.maxX, box.maxY, box.maxZ));
        }
        return boxes;
    }

    @SuppressWarnings({"rawtypes", "unchecked"})
    private static String nameOf(Property property, Comparable value) {
        return property.getName(value);
    }

    private static String nameOf(PushReaction reaction) {
        return switch (reaction) {
            case NORMAL -> "normal";
            case DESTROY -> "destroy";
            case BLOCK -> "block";
            case IGNORE -> "ignore";
            case PUSH_ONLY -> "push_only";
        };
    }

    private static JsonElement location(SoundEvent sound) {
        return sound == null ? JsonNull.INSTANCE : new JsonPrimitive(sound.getLocation().toString());
    }

    private static JsonElement location(ResourceLocation location) {
        return location == null ? JsonNull.INSTANCE : new JsonPrimitive(location.toString());
    }

    private static JsonArray list(List<JsonArray> elements) {
        JsonArray list = new JsonArray();
        for (JsonArray element : elements) {
            list.add(element);
        }
        return list;
    }

    private static JsonArray array(Object... values) {
        JsonArray array = new JsonArray();
        for (Object value : values) {
            switch (value) {
                case Integer i -> array.add(i);
                case Double d -> array.add(d);
                case Boolean b -> array.add(b);
                case String s -> array.add(s);
                case JsonElement e -> array.add(e);
                case null -> array.add(JsonNull.INSTANCE);
                default -> throw new IllegalArgumentException("cannot write " + value.getClass());
            }
        }
        return array;
    }
}
