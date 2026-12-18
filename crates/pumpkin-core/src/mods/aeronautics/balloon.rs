//! Aeronautics' `BalloonMap`: the balloons of the world that no sub-level
//! holds, and the heaters that fill them.
//!
//! It keeps what their clients are told of them, and how a balloon's gas
//! follows its craft into a sub-level and back.
//!
//! The lift of an assembled craft is `pumpkin_sublevel::aero`; a balloon in
//! the world lifts nothing, but its gas is kept, so a craft assembled out
//! of a heated balloon rises at once. Ported from
//! `A:content.blocks.hot_air.balloon.map` (Create: Aeronautics for 1.21.1,
//! MIT licensed).

use pumpkin_sublevel::{
    Balloon, Cast, Cells, ClientBalloonInfo, GAS_GONE, Measure, balloon_cells, cast_of,
};
use pumpkin_util::math::position::BlockPos;
use pumpkin_util::math::vector3::Vector3;

use crate::world::World;
use crate::world::sublevel::aero;

/// How far from its heater a balloon of the world may reach, sideways and
/// down. Aeronautics' flood knows no bound; the plotyard's does.
const REACH: i32 = 80;
/// How long, in ticks, gas placed back into the world waits for the
/// heaters to find its balloon again.
const SEED_LIFE: u32 = 200;

/// A heater feeding a balloon of the world.
struct Heater {
    position: BlockPos,
    cast: BlockPos,
    output: f32,
}

/// A balloon of the world: its cells are world blocks.
struct WorldBalloon {
    gas: Balloon,
    air: Vec<[i32; 3]>,
    heaters: Vec<Heater>,
}

impl WorldBalloon {
    /// `Measure` of the balloon: its air cells and what its heaters feed.
    fn measure(&self) -> Measure {
        Measure {
            air: self.air.clone(),
            pivot_offset: [0.0; 3],
            casts: self
                .heaters
                .iter()
                .map(|heater| Cast {
                    heater: cell_of(heater.position),
                    cell: cell_of(heater.cast),
                    output: heater.output,
                })
                .collect(),
        }
    }
}

/// Aeronautics' `BalloonMap` of one world.
#[derive(Default)]
pub struct WorldBalloons {
    balloons: Vec<WorldBalloon>,
    /// Gas placed back into the world with its craft, by a cell of its
    /// balloon, and the tick it stops waiting.
    seeds: Vec<(BlockPos, f32, u32)>,
    tick: u32,
}

/// The cell of the block `position`.
const fn cell_of(position: BlockPos) -> [i32; 3] {
    [position.0.x, position.0.y, position.0.z]
}

const fn block_of(cell: [i32; 3]) -> BlockPos {
    BlockPos(Vector3::new(cell[0], cell[1], cell[2]))
}

/// The blocks of the world within `REACH` of a heater, for the floods.
struct WorldCells<'w> {
    world: &'w World,
    min: [i32; 3],
    max: [i32; 3],
}

impl<'w> WorldCells<'w> {
    fn about(world: &'w World, heater: BlockPos) -> Self {
        let top = world.min_y + world.dimension.height;
        let mut min = cell_of(heater);
        let mut max = min;
        for axis in 0..3 {
            min[axis] -= REACH;
            max[axis] += REACH;
        }
        min[1] = min[1].max(world.min_y);
        max[1] = max[1].min(top - 1);
        Self { world, min, max }
    }
}

impl Cells for WorldCells<'_> {
    fn inside(&self, cell: [i32; 3]) -> bool {
        (0..3).all(|axis| cell[axis] >= self.min[axis] && cell[axis] <= self.max[axis])
            && self
                .world
                .level
                .is_chunk_loaded(&block_of(cell).chunk_position())
    }

    fn sealed(&self, cell: [i32; 3]) -> bool {
        aero::airtight(self.world.get_block(&block_of(cell)))
    }

    fn capped(&self, cell: [i32; 3]) -> bool {
        let top = self.world.min_y + self.world.dimension.height;
        for y in cell[1] + 1..top {
            if aero::airtight(
                self.world
                    .get_block(&BlockPos(Vector3::new(cell[0], y, cell[2]))),
            ) {
                return true;
            }
        }
        false
    }

    fn solid(&self, cell: [i32; 3]) -> bool {
        aero::collision_shape(self.world.get_block_state(&block_of(cell))).is_solid()
    }
}

/// `BlockEntityLiftingGasProvider.getRaycastedPosition`: the cell the
/// heater at `position` fills from, if the first thing with a collision
/// shape above it is an envelope.
#[must_use]
pub fn cast_position(world: &World, heater: &BlockPos) -> Option<BlockPos> {
    cast_of(&WorldCells::about(world, *heater), cell_of(*heater)).map(block_of)
}

impl WorldBalloons {
    /// What a client is told of the balloon holding `cell`.
    #[must_use]
    pub fn info_at(&self, cell: BlockPos) -> Option<ClientBalloonInfo> {
        let cell = cell_of(cell);
        self.balloons
            .iter()
            .find(|balloon| balloon.gas.holds(cell))
            .map(|balloon| balloon.gas.info())
    }

    /// `tryJoinBalloon` and `tryCreateBalloon`: the heater at `position`
    /// joins the balloon its cast is in, or the flood from its cast makes
    /// one. What a client is told of it, or `None` when there is no balloon
    /// to fill.
    pub fn join(
        &mut self,
        world: &World,
        position: BlockPos,
        cast: BlockPos,
        output: f32,
    ) -> Option<ClientBalloonInfo> {
        let cast_cell = cell_of(cast);
        if let Some(index) = self
            .balloons
            .iter()
            .position(|balloon| balloon.gas.holds(cast_cell))
        {
            let balloon = &mut self.balloons[index];
            match balloon
                .heaters
                .iter_mut()
                .find(|heater| heater.position == position)
            {
                Some(heater) => heater.output = output,
                None => balloon.heaters.push(Heater {
                    position,
                    cast,
                    output,
                }),
            }
            let measure = balloon.measure();
            balloon.gas.measure(&measure);
            return Some(balloon.gas.info());
        }
        let cells = balloon_cells(&WorldCells::about(world, position), cast_cell)?;
        let air: Vec<[i32; 3]> = cells
            .iter()
            .copied()
            .filter(|cell| world.get_block_state(&block_of(*cell)).is_air())
            .collect();
        let mut gas = Balloon::new(
            cells,
            cast_cell,
            0.0,
            &Measure {
                air: air.clone(),
                pivot_offset: [0.0; 3],
                casts: vec![Cast {
                    heater: cell_of(position),
                    cell: cast_cell,
                    output,
                }],
            },
        );
        // Gas the craft brought back from a sub-level is its balloon's.
        let mut taken = Vec::new();
        for (index, (cell, fill, _)) in self.seeds.iter().enumerate() {
            if gas.holds(cell_of(*cell)) {
                gas.fill += fill;
                taken.push(index);
            }
        }
        for index in taken.into_iter().rev() {
            self.seeds.remove(index);
        }
        let info = gas.info();
        self.balloons.push(WorldBalloon {
            gas,
            air,
            heaters: vec![Heater {
                position,
                cast,
                output,
            }],
        });
        Some(info)
    }

    /// `checkHeaters`: a heater that stopped outputting, or was removed,
    /// leaves its balloon.
    pub fn leave(&mut self, position: &BlockPos) {
        for balloon in &mut self.balloons {
            if let Some(index) = balloon.heaters.iter().position(|h| h.position == *position) {
                balloon.heaters.remove(index);
                let measure = balloon.measure();
                balloon.gas.measure(&measure);
            }
        }
    }

    /// A heater's new output reaches its balloon.
    pub fn set_output(&mut self, position: &BlockPos, output: f32) -> bool {
        let Some(balloon) = self
            .balloons
            .iter_mut()
            .find(|balloon| balloon.heaters.iter().any(|h| h.position == *position))
        else {
            return false;
        };
        let Some(heater) = balloon
            .heaters
            .iter_mut()
            .find(|heater| heater.position == *position)
        else {
            return false;
        };
        heater.output = output;
        let measure = balloon.measure();
        balloon.gas.measure(&measure);
        true
    }

    /// `Balloon.tick` and `removeBalloons`, every tick.
    fn tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
        self.seeds.retain(|(_, _, until)| *until > self.tick);
        for balloon in &mut self.balloons {
            balloon.gas.advance(TICK_DT);
        }
        self.balloons
            .retain(|balloon| balloon.gas.info().target > GAS_GONE || balloon.gas.fill > GAS_GONE);
    }

    /// A craft assembled out of `region` takes its balloons' gas with it:
    /// the gas by the block each balloon fills from, and those balloons go.
    pub fn take_seeds_in(
        &mut self,
        min: Vector3<i32>,
        max: Vector3<i32>,
    ) -> Vec<(Vector3<i32>, f32)> {
        let mut seeds = Vec::new();
        let mut taken = Vec::new();
        for (index, balloon) in self.balloons.iter().enumerate() {
            let controller = block_of(balloon.gas.controller()).0;
            let inside = |low: Vector3<i32>, high: Vector3<i32>| {
                controller.x >= low.x
                    && controller.x <= high.x
                    && controller.y >= low.y
                    && controller.y <= high.y
                    && controller.z >= low.z
                    && controller.z <= high.z
            };
            if inside(min, max) {
                seeds.push((controller, balloon.gas.fill));
                taken.push(index);
            }
        }
        for index in taken.into_iter().rev() {
            self.balloons.remove(index);
        }
        seeds
    }

    /// Gas placed back into the world at `cell`, a cell of the balloon
    /// the heaters will find again.
    pub fn seed(&mut self, cell: BlockPos, fill: f32) {
        if fill > GAS_GONE {
            self.seeds
                .push((cell, fill, self.tick.wrapping_add(SEED_LIFE)));
        }
    }
}

/// Seconds a game tick lasts.
const TICK_DT: f32 = 0.05;

/// `BalloonMap.tick`: the gas of the world's balloons, every tick.
pub fn tick_world(world: &World) {
    let mut balloons = world
        .balloons
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    balloons.tick();
}
