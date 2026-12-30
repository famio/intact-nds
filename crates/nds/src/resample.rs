//! The mixer's samples to the host's rate, by cubic (Catmull-Rom) interpolation.

/// What the mixer gives a second: one sample every 1024 cycles of the bus.
pub const SOURCE_RATE: f64 = 33_513_982.0 / 1024.0;

#[derive(Clone)]
pub struct Resampler {
    rate: f64,
    ratio: f64,
    step: f64,
    /// Where the next output sample falls, in input samples past `history[1]`.
    pos: f64,
    history: [[f32; 2]; 4],
    out: Vec<f32>,
}

impl Resampler {
    pub fn new(rate: u32) -> Self {
        let mut r = Self {
            rate: rate as f64,
            ratio: 1.0,
            step: 0.0,
            pos: 0.0,
            history: [[0.0; 2]; 4],
            out: Vec::new(),
        };
        r.set_ratio(1.0);
        r
    }

    /// Scales the output rate; values outside 0.5..=2 are clamped.
    pub fn set_ratio(&mut self, ratio: f64) {
        self.ratio = if ratio.is_finite() {
            ratio.clamp(0.5, 2.0)
        } else {
            1.0
        };
        self.step = SOURCE_RATE / (self.rate * self.ratio);
    }

    pub fn push(&mut self, sample: [f32; 2]) {
        self.history = [self.history[1], self.history[2], self.history[3], sample];
        // Output samples between history[1] and history[2].
        while self.pos < 1.0 {
            let t = self.pos as f32;
            for side in 0..2 {
                let [p0, p1, p2, p3] = self.history.map(|h| h[side]);
                let cubic = 3.0 * (p1 - p2) + p3 - p0;
                let square = 2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3;
                let value = p1 + 0.5 * t * (p2 - p0 + t * (square + t * cubic));
                // The curve can go past its points.
                self.out.push(value.clamp(-1.0, 1.0));
            }
            self.pos += self.step;
        }
        self.pos -= 1.0;
    }

    pub fn drain(&mut self, out: &mut Vec<f32>) {
        out.append(&mut self.out);
    }
}
