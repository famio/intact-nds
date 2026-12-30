//! What the geometry engine makes of its commands: the matrices, the lights, and the list of
//! polygons. None of the commands' times hang on it, so it may run them later, and on another
//! thread.

use intact_state::snapshot;

use crate::HEIGHT;
use crate::clip::{Corner, clip};
use crate::engine::expand;
use crate::geometry::{
    CLEAR_STACKS, CORNERS, DOT_DEPTH, List, POLYGONS, POP, PUSH, Polygon, RESTORE, STORE, Stacks,
    VERTICES, Vertex, attribute, entries,
};

const ONE: i32 = 1 << 12;

/// 12 bits of fraction, row by row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Matrix {
    pub m: [i32; 16],
}
snapshot!(Matrix { m: [i32; 16] });

impl Default for Matrix {
    fn default() -> Self {
        Self::from_fn(|row, column| if row == column { ONE } else { 0 })
    }
}

impl Matrix {
    fn from_fn(value: impl Fn(usize, usize) -> i32) -> Self {
        Self { m: std::array::from_fn(|n| value(n / 4, n % 4)) }
    }

    /// The matrix the parameters of a command give: `columns` a row, and what they leave out as
    /// in the unit matrix.
    fn of(parameters: &[u32], columns: usize) -> Self {
        let unit = Self::default();
        Self::from_fn(|row, column| match parameters.get(row * columns + column) {
            Some(&value) if column < columns => value as i32,
            _ => unit.m[row * 4 + column],
        })
    }

    /// `self` x `other`.
    fn times(&self, other: &Self) -> Self {
        Self::from_fn(|row, column| {
            let sum = (0..4).fold(0i64, |sum, n| {
                let product = self.m[row * 4 + n] as i64 * other.m[n * 4 + column] as i64;
                sum.wrapping_add(product)
            });
            (sum >> 12) as i32
        })
    }

    /// The line vector times this, with the fraction bits of both.
    fn apply<const N: usize>(&self, vector: [i32; N], column: usize) -> i64 {
        (0..N).fold(0, |sum: i64, n| {
            sum.wrapping_add(vector[n] as i64 * self.m[n * 4 + column] as i64)
        })
    }

    /// A direction turned by it, in the fraction bits it came with.
    fn turn(&self, vector: [i32; 3]) -> [i32; 3] {
        std::array::from_fn(|column| (self.apply(vector, column) >> 12) as i32)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Light {
    vector: [i32; 3],
    half: [i32; 3],
    color: u32,
}
snapshot!(Light {
    vector: [i32; 3],
    half: [i32; 3],
    color: u32,
});

#[derive(Clone)]
pub struct Shapes {
    pub mode: u32,
    pub projection: Matrix,
    pub position: Matrix,
    pub direction: Matrix,
    pub texture: Matrix,
    pub projection_stack: Matrix,
    pub texture_stack: Matrix,
    pub position_stack: [Matrix; 32],
    pub direction_stack: [Matrix; 32],
    pub stacks: Stacks,
    /// Position x projection, worked out anew after either changed.
    pub clip: Option<Matrix>,

    pub viewport: u32,
    pub lights: [Light; 4],
    /// DIF_AMB and SPE_EMI.
    pub material: [u32; 2],
    pub shininess: [u32; 32],
    /// POLYGON_ATTR as last set, and as the vertex list in hand has it.
    pub next_attributes: u32,
    pub attributes: u32,
    pub texture_control: u32,
    pub palette_base: u32,
    /// DISP_1DOT_DEPTH.
    pub dot_depth: u32,
    pub color: [u8; 3],
    /// The texture coordinates as set, and as transformed.
    pub given: [i32; 2],
    pub coordinates: [i32; 2],
    pub vertex: [i32; 3],

    pub primitive: u32,
    /// The corners of the polygon in hand, and where in the list those that are there as they
    /// are have gone.
    pub corners: [Corner; 4],
    pub placed: [Option<u16>; 4],
    pub held: u32,
    /// Whether the triangle to come in a strip is one of those the other way round.
    pub odd: bool,

    pub box_result: bool,
    pub position_result: [i32; 4],
    pub vector_result: [i32; 3],

    /// The list being made, and whether something had no room in it.
    pub making: List,
    pub overflow: bool,
    /// How many corners were given since the last swap.
    pub given_corners: u32,
}

fn channels(color: u32) -> [u8; 3] {
    let [red, green, blue, _] = expand(color as u16).to_le_bytes();
    [red, green, blue]
}

/// The three signed 10-bit numbers of a parameter.
fn tens(parameter: u32) -> [i32; 3] {
    [0, 10, 20].map(|at| (parameter << (22 - at)) as i32 >> 22)
}

/// The lower and the upper halfword, signed.
fn halves(parameter: u32) -> [i32; 2] {
    [parameter as i16 as i32, (parameter >> 16) as i16 as i32]
}

impl Shapes {
    pub fn new() -> Self {
        Self {
            mode: 0,
            projection: Matrix::default(),
            position: Matrix::default(),
            direction: Matrix::default(),
            texture: Matrix::default(),
            projection_stack: Matrix::default(),
            texture_stack: Matrix::default(),
            position_stack: [Matrix::default(); 32],
            direction_stack: [Matrix::default(); 32],
            stacks: Stacks::default(),
            clip: None,
            viewport: 0xBFFF_0000,
            lights: Default::default(),
            material: [0; 2],
            shininess: [0; 32],
            next_attributes: 0,
            attributes: 0,
            texture_control: 0,
            palette_base: 0,
            // A guess: devkitPro's gl2d never sets it, and draws dots.
            dot_depth: 0x7FFF,
            color: [0; 3],
            given: [0; 2],
            coordinates: [0; 2],
            vertex: [0; 3],
            primitive: 0,
            corners: Default::default(),
            placed: [None; 4],
            held: 0,
            odd: false,
            box_result: false,
            position_result: [0; 4],
            vector_result: [0; 3],
            making: List::default(),
            overflow: false,
            given_corners: 0,
        }
    }

    pub fn sane(&self) -> bool {
        let made = self.making.vertices.len();
        self.primitive < 4
            && self.held < [3, 4, 3, 4][self.primitive as usize]
            && self.placed.iter().flatten().all(|&n| (n as usize) < made)
            && self.making.sane()
    }

    /// Takes over what `Geometry` has too: the mode, the attributes to come and in use, and the
    /// stacks' levels.
    pub fn stand_as(&mut self, mode: u32, attributes: [u32; 2], stacks: Stacks) {
        self.mode = mode;
        [self.next_attributes, self.attributes] = attributes;
        self.stacks = stacks;
    }

    pub fn stands_as(&self, mode: u32, attributes: [u32; 2], stacks: Stacks) -> bool {
        (self.mode, [self.next_attributes, self.attributes], self.stacks) == (mode, attributes, stacks)
    }

    /// Runs `commands`, whole ones, that have a parameter each.
    pub fn run(&mut self, commands: &[u8], parameters: &[u32]) {
        let mut at = 0;
        while at < commands.len() {
            let command = commands[at];
            let next = at + entries(command);
            self.execute(command, &parameters[at..next]);
            at = next;
        }
    }

    /// Changes the list made for the one drawn, `drawn`, counting in `swaps` where that is another.
    pub fn swap(&mut self, mode: u32, drawn: &mut List, swaps: &mut u64) {
        *swaps += (self.making != *drawn) as u64;
        std::mem::swap(&mut self.making, drawn);
        self.making.polygons.clear();
        self.making.vertices.clear();
        self.making.mode = mode;
        self.placed = [None; 4];
        self.given_corners = 0;
    }

    /// How far it is: the corners given since the last swap, and the polygons and vertices these
    /// have made.
    pub fn made(&self) -> u64 {
        let List { polygons, vertices, .. } = &self.making;
        (self.given_corners as u64) << 32 | (polygons.len() as u64) << 16 | vertices.len() as u64
    }

    pub fn made_of(made: u64) -> [u32; 3] {
        [(made >> 32) as u32, made as u32 >> 16, made as u32 & 0xFFFF]
    }

    #[cfg(test)]
    pub fn hold(&mut self, primitive: u32, held: u32) {
        (self.primitive, self.held) = (primitive, held);
    }

    // The commands.

    fn execute(&mut self, command: u8, p: &[u32]) {
        match command {
            0x10 => self.mode = p[0] & 3,
            PUSH | STORE => {
                let at = self.stacks.follow(command, self.mode, p[0]);
                match self.mode {
                    0 => self.projection_stack = self.projection,
                    3 => self.texture_stack = self.texture,
                    _ => {
                        self.position_stack[at] = self.position;
                        self.direction_stack[at] = self.direction;
                    }
                }
            }
            POP | RESTORE => {
                let at = self.stacks.follow(command, self.mode, p[0]);
                match self.mode {
                    0 => self.projection = self.projection_stack,
                    3 => self.texture = self.texture_stack,
                    _ => {
                        self.position = self.position_stack[at];
                        self.direction = self.direction_stack[at];
                    }
                }
                self.clip = None;
            }
            0x15 => self.load_matrix(Matrix::default()),
            0x16 => self.load_matrix(Matrix::of(p, 4)),
            0x17 => self.load_matrix(Matrix::of(p, 3)),
            0x18 => self.multiply(&Matrix::of(p, 4), true),
            0x19 | 0x1A => self.multiply(&Matrix::of(p, 3), true),
            0x1B => {
                let scale = |row, column| match row {
                    3 => (column == 3) as i32 * ONE,
                    _ => (column == row) as i32 * p[row] as i32,
                };
                // The directions keep their length.
                self.multiply(&Matrix::from_fn(scale), false);
            }
            0x1C => {
                let mut matrix = Matrix::default();
                for (to, &value) in matrix.m[12..15].iter_mut().zip(p) {
                    *to = value as i32;
                }
                self.multiply(&matrix, true);
            }
            0x20 => self.color = channels(p[0]),
            0x21 => self.normal(tens(p[0])),
            0x22 => {
                self.given = halves(p[0]);
                self.coordinates = self.given;
                if self.texture_control >> 30 == 1 {
                    let [s, t] = self.given;
                    self.coordinates = std::array::from_fn(|column| {
                        (self.texture.apply([s, t, 1, 1], column) >> 12) as i16 as i32
                    });
                }
            }
            0x23 => {
                let [x, y] = halves(p[0]);
                self.add_vertex([x, y, halves(p[1])[0]]);
            }
            0x24 => self.add_vertex(tens(p[0]).map(|value| value << 6)),
            0x25 => {
                let [x, y] = halves(p[0]);
                self.add_vertex([x, y, self.vertex[2]]);
            }
            0x26 => {
                let [x, z] = halves(p[0]);
                self.add_vertex([x, self.vertex[1], z]);
            }
            0x27 => {
                let [y, z] = halves(p[0]);
                self.add_vertex([self.vertex[0], y, z]);
            }
            0x28 => {
                let by = tens(p[0]);
                self.add_vertex(std::array::from_fn(|n| {
                    self.vertex[n].wrapping_add(by[n]) as i16 as i32
                }));
            }
            0x29 => self.next_attributes = p[0],
            0x2A => self.texture_control = p[0],
            0x2B => self.palette_base = p[0] & 0x1FFF,
            0x30 => {
                self.material[0] = p[0];
                if p[0] & 1 << 15 != 0 {
                    self.color = channels(p[0]);
                }
            }
            0x31 => self.material[1] = p[0],
            0x32 => {
                let vector = self.direction.turn(tens(p[0]));
                let [x, y, z] = vector;
                let light = &mut self.lights[p[0] as usize >> 30];
                light.vector = vector;
                // Half way to the line of sight, (0, 0, -1).
                light.half = [x >> 1, y >> 1, z - 512 >> 1];
            }
            0x33 => self.lights[p[0] as usize >> 30].color = p[0],
            0x34 => self.shininess.copy_from_slice(p),
            0x40 => {
                self.primitive = p[0] & 3;
                self.attributes = self.next_attributes;
                self.held = 0;
                self.odd = false;
            }
            0x60 => self.viewport = p[0],
            0x70 => self.box_test(p),
            0x71 => {
                let [x, y] = halves(p[0]);
                self.vertex = [x, y, halves(p[1])[0]];
                self.position_result = self.clip_position(self.vertex);
            }
            0x72 => {
                let vector = tens(p[0]);
                self.vector_result = std::array::from_fn(|column| {
                    // 9 and 12 bits of fraction to 12, and only the sign above them.
                    ((self.direction.apply(vector, column) >> 9) as i32) << 19 >> 19
                });
            }
            CLEAR_STACKS => self.stacks.clear(),
            DOT_DEPTH => {
                let (value, mask) = (p[0] & 0xFFFF, p[0] >> 16);
                self.dot_depth = self.dot_depth & !mask | value & mask;
            }
            _ => {}
        }
    }

    fn current(&mut self) -> &mut Matrix {
        match self.mode {
            0 => &mut self.projection,
            3 => &mut self.texture,
            _ => &mut self.position,
        }
    }

    fn load_matrix(&mut self, matrix: Matrix) {
        *self.current() = matrix;
        if self.mode == 2 {
            self.direction = matrix;
        }
        self.clip = None;
    }

    fn multiply(&mut self, by: &Matrix, directions: bool) {
        let current = self.current();
        *current = by.times(current);
        if self.mode == 2 && directions {
            self.direction = by.times(&self.direction);
        }
        self.clip = None;
    }

    pub fn clip_matrix(&mut self) -> &Matrix {
        self.clip.get_or_insert_with(|| self.position.times(&self.projection))
    }

    fn clip_position(&mut self, [x, y, z]: [i32; 3]) -> [i32; 4] {
        let matrix = self.clip_matrix();
        std::array::from_fn(|column| (matrix.apply([x, y, z, ONE], column) >> 12) as i32)
    }

    /// The colour a surface with this normal has in the lights.
    ///
    /// GBATEK gives the sums; how the console rounds in between is not known.
    fn normal(&mut self, given: [i32; 3]) {
        if self.texture_control >> 30 == 2 {
            // GBATEK's 9 and 12 bits of fraction to 4 would be a shift by 17. That makes
            // devkitPro's Env_Mapping sample, whose matrix has the texture's size with 16 bits,
            // go round 16 times: here a matrix's 1.0 is a sixteenth of a texel.
            self.coordinates = std::array::from_fn(|column| {
                let moved = (self.texture.apply(given, column) >> 21) as i32;
                self.given[column].wrapping_add(moved) as i16 as i32
            });
        }
        let normal = self.direction.turn(given);
        let dot = |vector: &[i32; 3]| {
            let sum = (0..3).fold(0i64, |sum, n| sum + vector[n] as i64 * normal[n] as i64);
            // 0 to 1 with 9 bits of fraction.
            (-(sum >> 9)).clamp(0, 512) as u32
        };
        let channel = |color: u32, n: u32| color >> (n * 5) & 31;
        let [diffuse_ambient, specular_emission] = self.material;
        let mut sums: [u32; 3] =
            std::array::from_fn(|n| channel(specular_emission >> 16, n as u32) << 14);
        for (n, light) in self.lights.iter().enumerate() {
            if self.attributes & 1 << n == 0 {
                continue;
            }
            let diffuse = dot(&light.vector);
            let along = dot(&light.half);
            let mut shine = along * along >> 9;
            if specular_emission & 1 << 15 != 0 {
                let at = (shine >> 2).min(127);
                let entry = self.shininess[at as usize / 4] >> (at % 4 * 8) & 0xFF;
                shine = entry * 2;
            }
            for (n, sum) in sums.iter_mut().enumerate() {
                let n = n as u32;
                let surface = channel(specular_emission, n) * shine
                    + channel(diffuse_ambient, n) * diffuse
                    + (channel(diffuse_ambient >> 16, n) << 9);
                *sum += channel(light.color, n) * surface;
            }
        }
        let color = (0..3).fold(0, |all, n| all | (sums[n] >> 14).min(31) << (n * 5));
        self.color = channels(color);
    }

    fn add_vertex(&mut self, vertex: [i32; 3]) {
        self.given_corners = self.given_corners.wrapping_add(1);
        self.vertex = vertex;
        if self.texture_control >> 30 == 3 {
            // A guess, by what holds for the normals: see there.
            self.coordinates = std::array::from_fn(|column| {
                let moved = (self.texture.apply(vertex, column) >> 24) as i32;
                self.given[column].wrapping_add(moved) as i16 as i32
            });
        }
        let corner = Corner {
            at: self.clip_position(vertex),
            color: self.color.map(i32::from),
            texture: self.coordinates,
        };
        let n = self.held as usize;
        self.corners[n] = corner;
        self.placed[n] = None;
        self.held += 1;
        // Strips go on with the last two; the others begin anew.
        match (self.primitive, self.held) {
            (0, 3) => {
                self.add_polygon(&[0, 1, 2]);
                self.held = 0;
            }
            (1, 4) => {
                self.add_polygon(&[0, 1, 2, 3]);
                self.held = 0;
            }
            (2, 3) => {
                let order = if self.odd { [1, 0, 2] } else { [0, 1, 2] };
                self.add_polygon(&order);
                self.odd = !self.odd;
                self.corners.copy_within(1..3, 0);
                self.placed.copy_within(1..3, 0);
                self.held = 2;
            }
            (3, 4) => {
                self.add_polygon(&[0, 1, 3, 2]);
                self.corners.copy_within(2..4, 0);
                self.placed.copy_within(2..4, 0);
                self.held = 2;
            }
            _ => {}
        }
    }

    /// Puts the polygon of these corners in the list, if any of it can be seen.
    fn add_polygon(&mut self, order: &[usize]) {
        let corners = order.iter().map(|&n| self.corners[n]);
        let mut polygon = [Corner::default(); 4];
        polygon.iter_mut().zip(corners).for_each(|(to, corner)| *to = corner);
        let polygon = &polygon[..order.len()];
        let shown = match facing(polygon) {
            0 => true,
            side if side > 0 => self.attributes & attribute::FRONT != 0,
            _ => self.attributes & attribute::BACK != 0,
        };
        if !shown {
            return;
        }
        let Some(clipped) = clip(polygon, self.attributes & attribute::PAST_FAR != 0) else {
            return;
        };
        let corners = clipped.corners();
        let on_screen: [Vertex; CORNERS] = std::array::from_fn(|n| match corners.get(n) {
            Some(corner) => self.project(corner),
            None => Vertex::default(),
        });
        let on_screen = &on_screen[..corners.len()];
        if self.attributes & attribute::FAR_DOTS == 0 {
            let dot = on_screen.iter().all(|v| (v.x, v.y) == (on_screen[0].x, on_screen[0].y));
            // 12 bits and 3 of fraction.
            if dot && corners.iter().all(|corner| corner.at[3] >> 9 > self.dot_depth as i32) {
                return;
            }
        }

        // The corners of a strip are there once, unless clipping made others of them.
        let place = |n: usize| if clipped.whole { self.placed[order[n]] } else { None };
        let added = (0..corners.len()).filter(|&n| place(n).is_none()).count();
        let list = &mut self.making;
        if list.polygons.len() == POLYGONS || list.vertices.len() + added > VERTICES {
            self.overflow = true;
            return;
        }
        let mut vertices = [0; CORNERS];
        for (n, vertex) in on_screen.iter().enumerate() {
            vertices[n] = place(n).unwrap_or_else(|| {
                list.vertices.push(*vertex);
                list.vertices.len() as u16 - 1
            });
        }
        list.polygons.push(Polygon {
            vertices,
            corners: corners.len() as u8,
            attributes: self.attributes,
            texture: self.texture_control,
            palette: self.palette_base,
        });
        for (n, &at) in order.iter().enumerate() {
            self.placed[at] = clipped.whole.then_some(vertices[n]);
        }
    }

    /// A corner within the view as it is on the screen. y counts from the top there, and
    /// one at the right or the lower edge comes out a pixel past it.
    ///
    /// z goes from 0 to 7FFFh, as the rear plane's depth does, with 9 bits of fraction: that it
    /// goes no further, so that a polygon at the far plane is still before a rear plane at
    /// 7FFFh, is a guess.
    fn project(&self, corner: &Corner) -> Vertex {
        let [x, y, z, w] = corner.at.map(i64::from);
        let [x1, y1, x2, y2] = self.viewport.to_le_bytes().map(i64::from);
        let (width, height) = (x2 - x1 + 1, y2 - y1 + 1);
        let w = w.max(1);
        let whole = |along: i64, size: i64| along.clamp(0, 2 * w) * size.max(0);
        let part = |along: i64, size: i64| whole(along, size) / (2 * w);
        let past = |along: i64, size: i64| (whole(along, size) % (2 * w)) as f32 / (2 * w) as f32;
        Vertex {
            x: (part(x + w, width) + x1).clamp(0, 511) as i32,
            y: (part(w - y, height) + HEIGHT as i64 - 1 - y2).clamp(0, 255) as i32,
            z: part(z + w, 0xFF_FE00) as u32,
            w: w as u32,
            color: corner.color.map(|channel| channel.clamp(0, 63) as u8),
            texture: corner.texture,
            past: [past(x + w, width), past(w - y, height)],
        }
    }

    fn box_test(&mut self, p: &[u32]) {
        let [x, y] = halves(p[0]);
        let [z, width] = halves(p[1]);
        let [height, depth] = halves(p[2]);
        let corners: [[i32; 4]; 8] = std::array::from_fn(|n| {
            let far = |bit: usize, size: i32| if n & bit != 0 { size } else { 0 };
            let sum = [x + far(1, width), y + far(2, height), z + far(4, depth)];
            self.clip_position(sum.map(|value| value as i16 as i32))
        });
        let past_far = self.attributes & attribute::PAST_FAR != 0;
        const FACES: [[usize; 4]; 6] = [
            [0, 1, 3, 2],
            [4, 5, 7, 6],
            [0, 1, 5, 4],
            [2, 3, 7, 6],
            [0, 2, 6, 4],
            [1, 3, 7, 5],
        ];
        self.box_result = FACES.iter().any(|face| {
            let face = face.map(|n| Corner { at: corners[n], ..Corner::default() });
            clip(&face, past_far).is_some()
        });
    }
}

/// Which side of a polygon is seen: above 0 the front, whose corners go anticlockwise, below it
/// the back, and 0 for a line or a dot, which has neither.
fn facing(corners: &[Corner]) -> i32 {
    let side = |[a, b, c]: [usize; 3]| {
        let [a, b, c] = [a, b, c].map(|n| {
            let [x, y, _, w] = corners[n].at;
            [x, y, w].map(i128::from)
        });
        let sum = a[0] * (b[1] * c[2] - b[2] * c[1])
            + a[1] * (b[2] * c[0] - b[0] * c[2])
            + a[2] * (b[0] * c[1] - b[1] * c[0]);
        sum.signum() as i32
    };
    match side([0, 1, 2]) {
        0 if corners.len() == 4 => side([0, 2, 3]),
        side => side,
    }
}

