use std::error::Error;
use std::fmt;

/// The most pixels a pixmap or mask may hold: 16384 × 16384, like the largest canvases.
pub const MAX_PIXELS: usize = 1 << 28;

/// The longest side a pixmap or mask may have, and the most the rasterizer covers at once.
pub const MAX_SIDE: u32 = 1 << 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SizeError {
    pub width: u32,
    pub height: u32,
}

impl fmt::Display for SizeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}x{} exceeds {MAX_PIXELS} pixels or {MAX_SIDE} on a side",
            self.width, self.height
        )
    }
}

impl Error for SizeError {}

pub(crate) fn area(width: u32, height: u32) -> Result<usize, SizeError> {
    usize::try_from(u64::from(width) * u64::from(height))
        .ok()
        .filter(|pixels| *pixels <= MAX_PIXELS && width.max(height) <= MAX_SIDE)
        .ok_or(SizeError { width, height })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn area_counts_pixels_within_the_limit() {
        assert_eq!(area(0, 5), Ok(0));
        assert_eq!(area(16384, 16384), Ok(MAX_PIXELS));
        assert_eq!(
            area(16385, 16384),
            Err(SizeError {
                width: 16385,
                height: 16384
            })
        );
        assert_eq!(
            area(u32::MAX, 0),
            Err(SizeError {
                width: u32::MAX,
                height: 0
            })
        );
        assert_eq!(
            area(MAX_SIDE + 1, 1),
            Err(SizeError {
                width: MAX_SIDE + 1,
                height: 1
            })
        );
        assert_eq!(area(MAX_SIDE, 2), Ok(1 << 17));
    }
}
