/* rdp/render.rs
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

//! Conversion of RDP framebuffer and pointer data into GDK objects.

use gtk::prelude::*;
use gtk::{cairo, gdk, glib, graphene, gsk};

use super::framebuffer::{Area, Framebuffer};

/// The remote desktop as textures, ready to be drawn.
#[derive(Debug, Default)]
pub struct DesktopTextures {
    width: u16,
    height: u16,
    content: Content,
}

#[derive(Debug, Default)]
enum Content {
    #[default]
    Empty,
    /// A single texture. Scaling it leaves no visible seams.
    Whole(gdk::Texture),
    /// A texture per tile, so that a change replaces only those it touches.
    Tiles(Vec<(Area, gdk::Texture)>),
}

impl DesktopTextures {
    /// Catches up with the framebuffer, as tiles or as a single texture.
    pub fn update(&mut self, framebuffer: &mut Framebuffer, tiled: bool) {
        let Some((width, height)) = framebuffer.size() else {
            return;
        };
        let resized = (self.width, self.height) != (width, height);
        let dirty = framebuffer.take_dirty_tiles();
        match &mut self.content {
            Content::Tiles(tiles) if tiled && !resized => {
                for index in dirty {
                    let (area, texture) = &mut tiles[index];
                    *texture = desktop_texture(framebuffer, *area, None);
                }
            }
            Content::Whole(previous) if !tiled && !resized => {
                if !dirty.is_empty() {
                    // Tell GTK what changed, so that only that gets redrawn.
                    // The texture is still uploaded as a whole.
                    let tiles = framebuffer.tiles();
                    let region = cairo::Region::create();
                    for index in dirty {
                        let area = tiles[index];
                        // Only fails when out of memory, which then merely
                        // makes GTK redraw everything.
                        let _ = region.union_rectangle(&cairo::RectangleInt::new(
                            area.x as i32,
                            area.y as i32,
                            area.width as i32,
                            area.height as i32,
                        ));
                    }
                    let area = whole(width, height);
                    let texture = desktop_texture(framebuffer, area, Some((&*previous, &region)));
                    *previous = texture;
                }
            }
            content if tiled => {
                let tiles = framebuffer.tiles().into_iter();
                *content = Content::Tiles(
                    tiles
                        .map(|area| (area, desktop_texture(framebuffer, area, None)))
                        .collect(),
                );
            }
            content => {
                let area = whole(width, height);
                *content = Content::Whole(desktop_texture(framebuffer, area, None));
            }
        }
        self.width = width;
        self.height = height;
    }

    pub fn is_empty(&self) -> bool {
        matches!(self.content, Content::Empty)
    }

    /// The size of the desktop in pixels.
    pub fn size(&self) -> (f32, f32) {
        (self.width.into(), self.height.into())
    }

    /// Draws the desktop so that it fills `bounds`.
    pub fn draw(
        &self,
        snapshot: &gtk::Snapshot,
        filter: gsk::ScalingFilter,
        bounds: &graphene::Rect,
    ) {
        self.for_each_texture(bounds, |texture, rect| {
            snapshot.append_scaled_texture(texture, filter, rect)
        });
    }

    /// Draws the desktop texel for texel at its size, in coordinates that are
    /// meant to be device pixels.
    ///
    /// Unlike `append_scaled_texture()`, `append_texture()` draws directly
    /// even when the renderer's scale misses 1 by a rounding error, as it does
    /// for some window sizes at fractional scales. `append_scaled_texture()`
    /// then goes through an offscreen whose blended edges leave seams between
    /// the tiles.
    pub fn draw_unscaled(&self, snapshot: &gtk::Snapshot) {
        let (width, height) = self.size();
        let bounds = graphene::Rect::new(0.0, 0.0, width, height);
        self.for_each_texture(&bounds, |texture, rect| snapshot.append_texture(texture, rect));
    }

    /// Calls `draw` with every texture and where it goes so that the desktop
    /// fills `bounds`.
    fn for_each_texture(
        &self,
        bounds: &graphene::Rect,
        mut draw: impl FnMut(&gdk::Texture, &graphene::Rect),
    ) {
        match &self.content {
            Content::Empty => {}
            Content::Whole(texture) => draw(texture, bounds),
            Content::Tiles(tiles) => {
                let scale_x = bounds.width() / f32::from(self.width);
                let scale_y = bounds.height() / f32::from(self.height);
                for (area, texture) in tiles {
                    draw(
                        texture,
                        &graphene::Rect::new(
                            bounds.x() + area.x as f32 * scale_x,
                            bounds.y() + area.y as f32 * scale_y,
                            area.width as f32 * scale_x,
                            area.height as f32 * scale_y,
                        ),
                    );
                }
            }
        }
    }
}

fn whole(width: u16, height: u16) -> Area {
    Area {
        x: 0,
        y: 0,
        width: width.into(),
        height: height.into(),
    }
}

/// Copies an area of the framebuffer into a texture. With `update`, the
/// texture is marked as the given one with only the region changed, which
/// lets GTK limit redrawing to that region.
fn desktop_texture(
    framebuffer: &Framebuffer,
    area: Area,
    update: Option<(&gdk::Texture, &cairo::Region)>,
) -> gdk::Texture {
    // The desktop is at most 65535 pixels wide and high, so this cannot
    // truncate.
    let mut builder = gdk::MemoryTextureBuilder::new()
        .set_bytes(Some(&glib::Bytes::from_owned(framebuffer.copy(area))))
        .set_width(area.width as i32)
        .set_height(area.height as i32)
        .set_stride(area.width * 4)
        .set_format(gdk::MemoryFormat::B8g8r8x8);
    if let Some((previous, region)) = update {
        builder = builder
            .set_update_texture(Some(previous))
            .set_update_region(Some(region));
    }
    builder.build()
}

pub fn pointer_cursor(
    data: Vec<u8>,
    width: u32,
    height: u32,
    hotspot_x: u32,
    hotspot_y: u32,
    connection_scale: f64,
) -> Option<gdk::Cursor> {
    let tex_w = i32::try_from(width).ok()?;
    let tex_h = i32::try_from(height).ok()?;
    let bytes = glib::Bytes::from_owned(data);
    let texture = gdk::MemoryTexture::new(
        tex_w,
        tex_h,
        gdk::MemoryFormat::R8g8b8a8,
        &bytes,
        width as usize * 4,
    );
    gdk::Cursor::from_callback(
        move |_cursor, _cursor_size, _scale, out_width, out_height, hx, hy| {
            *out_width = (width as f64 / connection_scale).round() as i32;
            *out_height = (height as f64 / connection_scale).round() as i32;
            *hx = (hotspot_x as f64 / connection_scale).round() as i32;
            *hy = (hotspot_y as f64 / connection_scale).round() as i32;
            texture.clone().upcast::<gdk::Texture>()
        },
        None,
    )
}
