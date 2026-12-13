/* rdp/framebuffer.rs
 *
 * Copyright 2026 Florian Richter
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! The remote desktop's pixels, shared between the RDP worker and the widget.
//!
//! The worker writes changed regions as they arrive and the widget collects
//! the changed tiles when it draws. Updates in between simply accumulate, so a
//! slow or hidden widget neither holds up the worker nor queues up frames.

use ironrdp_pdu::geometry::InclusiveRectangle;

/// Edge length of a tile, the granularity at which changes are tracked.
const TILE_SIZE: usize = 256;
const BYTES_PER_PIXEL: usize = 4;

/// An area of the framebuffer, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

#[derive(Debug, Default)]
pub struct Framebuffer {
    width: u16,
    height: u16,
    /// Tightly packed B8G8R8X8 pixels.
    pixels: Vec<u8>,
    /// Which tiles changed since [`Self::take_dirty_tiles`], row by row.
    dirty: Vec<bool>,
    /// Whether the widget has yet to react to an earlier change.
    announced: bool,
}

impl Framebuffer {
    /// The size in pixels, or `None` before the first update.
    pub fn size(&self) -> Option<(u16, u16)> {
        (!self.pixels.is_empty()).then_some((self.width, self.height))
    }

    /// Writes a changed region, given as packed `0x00RRGGBB` pixels, of a
    /// desktop of the given size. Returns whether the widget has to be told.
    pub fn apply(
        &mut self,
        pixels: &[u32],
        width: u16,
        height: u16,
        region: &InclusiveRectangle,
    ) -> bool {
        if region.left > region.right
            || region.top > region.bottom
            || region.right >= width
            || region.bottom >= height
        {
            return false;
        }

        if (self.width, self.height) != (width, height) {
            self.width = width;
            self.height = height;
            let size = usize::from(width) * usize::from(height) * BYTES_PER_PIXEL;
            self.pixels.clear();
            self.pixels.resize(size, 0);
            self.dirty.clear();
            self.dirty.resize(self.columns() * self.rows(), true);
        }

        let left = usize::from(region.left);
        let right = usize::from(region.right);
        let top = usize::from(region.top);
        let bottom = usize::from(region.bottom);
        let row_length = right - left + 1;
        for (y, source) in (top..=bottom).zip(pixels.chunks_exact(row_length)) {
            let start = self.offset(left, y);
            let target = &mut self.pixels[start..start + row_length * BYTES_PER_PIXEL];
            // 0x00RRGGBB in little endian is B8G8R8X8.
            for (target, source) in target.chunks_exact_mut(BYTES_PER_PIXEL).zip(source) {
                target.copy_from_slice(&source.to_le_bytes());
            }
        }

        let columns = self.columns();
        for row in top / TILE_SIZE..=bottom / TILE_SIZE {
            let start = row * columns;
            self.dirty[start + left / TILE_SIZE..=start + right / TILE_SIZE].fill(true);
        }
        !std::mem::replace(&mut self.announced, true)
    }

    /// Has the next change announced again.
    pub fn acknowledge(&mut self) {
        self.announced = false;
    }

    /// The indices of the tiles that changed since the last call.
    pub fn take_dirty_tiles(&mut self) -> Vec<usize> {
        self.dirty
            .iter_mut()
            .enumerate()
            .filter_map(|(index, dirty)| std::mem::take(dirty).then_some(index))
            .collect()
    }

    /// The areas of all tiles, by index.
    pub fn tiles(&self) -> Vec<Area> {
        tiles(self.width, self.height)
    }

    /// Copies an area into a tightly packed B8G8R8X8 buffer.
    pub fn copy(&self, area: Area) -> Vec<u8> {
        let mut data = Vec::with_capacity(area.width * area.height * BYTES_PER_PIXEL);
        for y in area.y..area.y + area.height {
            let start = self.offset(area.x, y);
            data.extend_from_slice(&self.pixels[start..start + area.width * BYTES_PER_PIXEL]);
        }
        data
    }

    fn offset(&self, x: usize, y: usize) -> usize {
        (y * usize::from(self.width) + x) * BYTES_PER_PIXEL
    }

    fn columns(&self) -> usize {
        usize::from(self.width).div_ceil(TILE_SIZE)
    }

    fn rows(&self) -> usize {
        usize::from(self.height).div_ceil(TILE_SIZE)
    }
}

/// The tiles of a desktop, row by row. Those at the right and bottom edges may
/// be smaller than the others.
fn tiles(width: u16, height: u16) -> Vec<Area> {
    let (width, height) = (usize::from(width), usize::from(height));
    let mut tiles = Vec::new();
    for y in (0..height).step_by(TILE_SIZE) {
        for x in (0..width).step_by(TILE_SIZE) {
            tiles.push(Area {
                x,
                y,
                width: TILE_SIZE.min(width - x),
                height: TILE_SIZE.min(height - y),
            });
        }
    }
    tiles
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: u16 = 600;
    const HEIGHT: u16 = 300;

    fn region(left: u16, top: u16, right: u16, bottom: u16) -> InclusiveRectangle {
        InclusiveRectangle {
            left,
            top,
            right,
            bottom,
        }
    }

    /// A 600x300 desktop, three by two tiles, without pending changes.
    fn framebuffer() -> Framebuffer {
        let mut framebuffer = Framebuffer::default();
        let pixels = vec![0; usize::from(WIDTH) * usize::from(HEIGHT)];
        let full = region(0, 0, WIDTH - 1, HEIGHT - 1);
        assert!(framebuffer.apply(&pixels, WIDTH, HEIGHT, &full));
        framebuffer.acknowledge();
        assert_eq!(framebuffer.take_dirty_tiles(), [0, 1, 2, 3, 4, 5]);
        framebuffer
    }

    #[test]
    fn has_no_size_before_the_first_update() {
        assert_eq!(Framebuffer::default().size(), None);
        assert_eq!(framebuffer().size(), Some((WIDTH, HEIGHT)));
    }

    #[test]
    fn writes_only_the_region() {
        let mut framebuffer = framebuffer();
        framebuffer.apply(
            &[0x112233, 0x445566, 0x778899, 0xaabbcc],
            WIDTH,
            HEIGHT,
            &region(10, 20, 11, 21),
        );
        let area = Area {
            x: 9,
            y: 20,
            width: 4,
            height: 2,
        };
        assert_eq!(
            framebuffer.copy(area),
            [
                [0, 0, 0, 0],
                [0x33, 0x22, 0x11, 0],
                [0x66, 0x55, 0x44, 0],
                [0, 0, 0, 0],
                [0, 0, 0, 0],
                [0x99, 0x88, 0x77, 0],
                [0xcc, 0xbb, 0xaa, 0],
                [0, 0, 0, 0],
            ]
            .concat()
        );
    }

    #[test]
    fn marks_the_tiles_a_region_touches() {
        let mut framebuffer = framebuffer();
        framebuffer.apply(&[0], WIDTH, HEIGHT, &region(599, 299, 599, 299));
        assert_eq!(framebuffer.take_dirty_tiles(), [5]);
        assert!(framebuffer.take_dirty_tiles().is_empty());

        framebuffer.apply(&[0; 4], WIDTH, HEIGHT, &region(255, 255, 256, 256));
        assert_eq!(framebuffer.take_dirty_tiles(), [0, 1, 3, 4]);
    }

    #[test]
    fn announces_changes_once_until_acknowledged() {
        let mut framebuffer = framebuffer();
        let pixel = region(0, 0, 0, 0);
        assert!(framebuffer.apply(&[0], WIDTH, HEIGHT, &pixel));
        assert!(!framebuffer.apply(&[0], WIDTH, HEIGHT, &pixel));
        framebuffer.acknowledge();
        assert!(framebuffer.apply(&[0], WIDTH, HEIGHT, &pixel));
    }

    #[test]
    fn a_new_size_changes_everything() {
        let mut framebuffer = framebuffer();
        framebuffer.apply(&[0], 300, 600, &region(0, 0, 0, 0));
        assert_eq!(framebuffer.size(), Some((300, 600)));
        assert_eq!(framebuffer.take_dirty_tiles(), [0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn rejects_regions_outside_the_desktop() {
        let mut framebuffer = framebuffer();
        assert!(!framebuffer.apply(&[0], WIDTH, HEIGHT, &region(600, 0, 600, 0)));
        assert!(framebuffer.take_dirty_tiles().is_empty());
    }

    #[test]
    fn edge_tiles_are_smaller() {
        let tiles = framebuffer().tiles();
        assert_eq!(tiles.len(), 6);
        assert_eq!(
            tiles[5],
            Area {
                x: 512,
                y: 256,
                width: 88,
                height: 44
            }
        );
    }
}
