/// Eight-bit coverage over a pixel grid, rows top to bottom: a glyph's mask as its rasterizer
/// left it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Coverage {
    pub width: usize,
    pub height: usize,
    pub alpha: Vec<u8>,
}

impl Coverage {
    pub fn get(&self, x: usize, y: usize) -> u8 {
        if x >= self.width {
            return 0;
        }
        self.alpha.get(y * self.width + x).copied().unwrap_or(0)
    }
}
