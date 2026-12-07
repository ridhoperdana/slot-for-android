use crate::quad::Quad;
use crate::recovery_pixels::RecoveryPixels;
use crate::shaders::{SPRITE_FRAG, SPRITE_VERT};
use crate::surface::{GfxError, OUT_H, out_w};

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct TexId(usize);

#[cfg(feature = "test-support")]
impl TexId {
    pub const fn from_raw(id: usize) -> Self {
        TexId(id)
    }
}

#[derive(Copy, Clone, PartialEq, Debug)]
pub enum Draw {
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        colour: [f32; 4],
    },
    Tex {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        tex: TexId,
        alpha: f32,
    },
    Turned {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        tex: TexId,
        alpha: f32,
        turn: f32,
    },
    /// A part of a texture (`uv`: left, top, width, height in 0..1 of it)
    /// on any four corners (top left, top right, bottom right, bottom
    /// left): a label's strip as it curls, a marker (beta21).
    Quad {
        corners: [[f32; 2]; 4],
        tex: TexId,
        uv: [f32; 4],
        alpha: f32,
    },
    Game,
    Shot {
        tex: TexId,
    },
    /// From here on, textures' light ink is redrawn from `paper` (its
    /// darkest) to `ink` (its brightest); None draws them as they are.
    /// Rects are never changed. Each draw_list starts with None.
    Ink(Option<InkMap>),
    /// From here on, sprites show only between `left` and `right` (canvas
    /// x), fading out over `feather` units at each edge; None shows them
    /// whole. Each draw_list starts with None.
    Span(Option<Span>),
}

/// Draw::Span's window: a long value scrolling in its row, cut softly.
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct Span {
    pub left: f32,
    pub right: f32,
    pub feather_left: f32,
    pub feather_right: f32,
}

// Inside mediump range (the fragment shader's), well past any canvas.
const SPAN_ALL: [f32; 4] = [-30_000.0, 30_000.0, 1.0, 1.0];

/// Draw::Ink's colours, straight RGB in 0..1.
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct InkMap {
    pub paper: [f32; 3],
    pub ink: [f32; 3],
}

#[derive(Clone)]
struct TexturePixels {
    w: u32,
    h: u32,
    filter: u32,
    rgba: std::sync::Arc<RecoveryPixels>,
}

pub struct Sprites {
    context_lost: bool,
    prog: gl::types::GLuint,
    white: gl::types::GLuint,
    textures: Vec<gl::types::GLuint>,
    sizes: Vec<(u32, u32)>,
    // Cast shadows are physical black coverage, never palette-remapped ink.
    shadow_textures: Vec<bool>,
    continuous_textures: Vec<bool>,
    /// Textures whose pixels the caller can draw again (cart labels): no CPU
    /// recovery copy is kept. A lost context brings them back as 1x1
    /// transparent placeholders until the caller uploads them again.
    volatile_textures: Vec<bool>,
    grid: [f32; 2],
    recovery: Option<Vec<TexturePixels>>,
    u_rect: gl::types::GLint,
    u_colour: gl::types::GLint,
    u_turn: gl::types::GLint,
    u_uv: gl::types::GLint,
    u_quad: gl::types::GLint,
    u_c01: gl::types::GLint,
    u_c23: gl::types::GLint,
    u_map: gl::types::GLint,
    u_paper: gl::types::GLint,
    u_ink: gl::types::GLint,
    u_span: gl::types::GLint,
    /// The Draw::Ink in force, kept across a list split by Game draws.
    ink: std::cell::Cell<Option<InkMap>>,
    /// The Draw::Span in force, the same way.
    span: std::cell::Cell<Option<Span>>,
}

impl Sprites {
    pub(crate) fn abandon_context(&mut self) {
        self.context_lost = true;
    }

    pub(crate) fn enable_recovery(&mut self) {
        assert!(
            self.textures.is_empty(),
            "enable recovery before creating textures"
        );
        self.recovery = Some(Vec::new());
    }

    pub(crate) fn restore_into(&self, target: &mut Self) -> Result<(), GfxError> {
        let pixels = self
            .recovery
            .as_ref()
            .ok_or_else(|| GfxError::Context("texture recovery was not enabled".into()))?;
        // Upload first without allocating a second CPU copy of every texture.
        for (i, p) in pixels.iter().enumerate() {
            if self.volatile_textures.get(i).copied().unwrap_or(false) {
                target.push(1, 1, &[0; 4], p.filter);
                continue;
            }
            p.rgba.with_rgba(|rgba| target.push(p.w, p.h, rgba, p.filter))
                .map_err(GfxError::Context)?;
        }
        target.shadow_textures.clone_from(&self.shadow_textures);
        target.continuous_textures.clone_from(&self.continuous_textures);
        target.volatile_textures.clone_from(&self.volatile_textures);
        target.recovery = Some(pixels.clone());
        Ok(())
    }

    /// Test the logical texture contents, independent of asynchronous packing.
    #[cfg(feature = "test-support")]
    pub(crate) fn hash_recovery(&self, hash: &mut impl std::hash::Hasher) -> Result<(), String> {
        use std::hash::Hash;
        self.recovery.is_some().hash(hash);
        self.shadow_textures.hash(hash);
        self.continuous_textures.hash(hash);
        self.volatile_textures.hash(hash);
        if let Some(pixels) = &self.recovery {
            pixels.len().hash(hash);
            for p in pixels {
                (p.w, p.h, p.filter).hash(hash);
                p.rgba.with_rgba(|rgba| rgba.hash(hash))?;
            }
        }
        Ok(())
    }

    pub(crate) fn recovery_bytes(&self) -> usize {
        self.recovery
            .as_ref()
            .map_or(0, |p| p.iter().map(|p| p.rgba.len()).sum())
    }

    pub fn new() -> Result<Self, GfxError> {
        let prog = crate::shaders::program(SPRITE_VERT, SPRITE_FRAG)?;
        let white = crate::gl::texture(
            1,
            1,
            gl::NEAREST,
            gl::CLAMP_TO_EDGE,
            gl::RGBA,
            Some(&[255u8; 4]),
        );
        let (u_rect, u_colour, u_turn, u_map, u_paper, u_ink, u_span, u_uv, u_quad, u_c01, u_c23);
        unsafe {
            gl::UseProgram(prog);
            gl::Uniform1i(crate::gl::uniform_location(prog, "u_tex"), 0);
            gl::Uniform2f(
                crate::gl::uniform_location(prog, "u_target"),
                out_w() as f32,
                OUT_H as f32,
            );
            u_rect = crate::gl::uniform_location(prog, "u_rect");
            u_colour = crate::gl::uniform_location(prog, "u_colour");
            u_turn = crate::gl::uniform_location(prog, "u_turn");
            u_map = crate::gl::uniform_location(prog, "u_map");
            u_paper = crate::gl::uniform_location(prog, "u_paper");
            u_ink = crate::gl::uniform_location(prog, "u_ink");
            u_span = crate::gl::uniform_location(prog, "u_span");
            u_uv = crate::gl::uniform_location(prog, "u_uv");
            u_quad = crate::gl::uniform_location(prog, "u_quad");
            u_c01 = crate::gl::uniform_location(prog, "u_c01");
            u_c23 = crate::gl::uniform_location(prog, "u_c23");
            gl::Uniform4f(u_uv, 0.0, 0.0, 1.0, 1.0);
            gl::Uniform1f(u_quad, 0.0);
            gl::Uniform1f(u_map, 0.0);
            gl::Uniform4f(u_span, SPAN_ALL[0], SPAN_ALL[1], SPAN_ALL[2], SPAN_ALL[3]);
        }
        Ok(Sprites {
            context_lost: false,
            prog,
            white,
            textures: Vec::new(),
            sizes: Vec::new(),
            shadow_textures: Vec::new(),
            continuous_textures: Vec::new(),
            volatile_textures: Vec::new(),
            grid: [1.0, 1.0],
            recovery: None,
            u_rect,
            u_colour,
            u_turn,
            u_uv,
            u_quad,
            u_c01,
            u_c23,
            u_map,
            u_paper,
            u_ink,
            u_span,
            ink: std::cell::Cell::new(None),
            span: std::cell::Cell::new(None),
        })
    }

    pub fn create_texture(&mut self, w: u32, h: u32, rgba: &[u8]) -> TexId {
        self.push(w, h, rgba, gl::LINEAR)
    }

    pub fn create_shadow_texture(&mut self, w: u32, h: u32, rgba: &[u8]) -> TexId {
        let id = self.create_texture(w, h, rgba);
        self.shadow_textures[id.0] = true;
        self.continuous_textures[id.0] = true;
        id
    }

    /// A paired face and cast texture must share the exact same continuous
    /// transform. Snapping only the face at its native size opens a seam.
    pub fn set_texture_continuous(&mut self, id: TexId, continuous: bool) {
        if let Some(flag) = self.continuous_textures.get_mut(id.0) { *flag = continuous; }
    }

    pub fn create_texture_nearest(&mut self, w: u32, h: u32, rgba: &[u8]) -> TexId {
        self.push(w, h, rgba, gl::NEAREST)
    }

    /// A texture the caller can always draw again (a cart's label from the
    /// face cache): its pixels live only on the GPU, never as a CPU recovery
    /// copy. After a context loss it comes back as a 1x1 transparent texture.
    pub fn create_volatile_texture(&mut self, w: u32, h: u32, rgba: &[u8]) -> TexId {
        self.push_with(w, h, rgba, gl::LINEAR, true)
    }

    pub fn is_volatile(&self, id: TexId) -> bool {
        self.volatile_textures.get(id.0).copied().unwrap_or(false)
    }

    /// Give a texture's GPU memory back but keep its id for reuse: it is 1x1
    /// transparent until its next update_texture.
    pub fn release_texture(&mut self, id: TexId) {
        self.update_texture(id, 1, 1, &[0; 4]);
    }

    fn push(&mut self, w: u32, h: u32, rgba: &[u8], filter: gl::types::GLenum) -> TexId {
        self.push_with(w, h, rgba, filter, false)
    }

    fn push_with(&mut self, w: u32, h: u32, rgba: &[u8], filter: gl::types::GLenum, volatile: bool) -> TexId {
        let tex = crate::gl::texture(w, h, filter, gl::CLAMP_TO_EDGE, gl::RGBA, Some(rgba));
        self.textures.push(tex);
        self.sizes.push((w, h));
        self.shadow_textures.push(false);
        self.continuous_textures.push(false);
        self.volatile_textures.push(volatile);
        if let Some(pixels) = &mut self.recovery {
            // Volatile: an empty placeholder keeps the indices aligned.
            let rgba: &[u8] = if volatile { &[] } else { rgba };
            pixels.push(TexturePixels {
                w,
                h,
                filter,
                rgba: RecoveryPixels::new(rgba),
            });
        }
        TexId(self.textures.len() - 1)
    }

    pub fn update_texture(&mut self, id: TexId, w: u32, h: u32, rgba: &[u8]) {
        let Some(tex) = self.textures.get(id.0) else {
            return;
        };
        if rgba.len() < (w * h * 4) as usize {
            return;
        }
        if let Some(size) = self.sizes.get_mut(id.0) {
            *size = (w, h);
        }
        let volatile = self.volatile_textures.get(id.0).copied().unwrap_or(false);
        if let Some(pixels) = self.recovery.as_mut().and_then(|r| r.get_mut(id.0)) {
            pixels.w = w;
            pixels.h = h;
            if !volatile { pixels.rgba = RecoveryPixels::new(rgba); }
        }
        unsafe {
            gl::BindTexture(gl::TEXTURE_2D, *tex);
            gl::PixelStorei(gl::UNPACK_ALIGNMENT, 1);
            gl::TexImage2D(
                gl::TEXTURE_2D,
                0,
                crate::gl::internal_format(gl::RGBA),
                w as i32,
                h as i32,
                0,
                gl::RGBA,
                gl::UNSIGNED_BYTE,
                rgba.as_ptr() as *const std::ffi::c_void,
            );
        }
    }

    /// `w` x `h` texels of `rgba` put at `x`, `y` in a texture already that
    /// size or larger, without reallocating it: a texture changing in small
    /// parts while it is drawn (a label's writing, step by step).
    pub fn update_texture_region(&mut self, id: TexId, x: u32, y: u32, w: u32, h: u32, rgba: &[u8]) {
        let (Some(tex), Some(&(tw, th))) = (self.textures.get(id.0), self.sizes.get(id.0)) else {
            return;
        };
        if w == 0 || h == 0 || x + w > tw || y + h > th || rgba.len() < (w * h * 4) as usize {
            return;
        }
        let volatile = self.volatile_textures.get(id.0).copied().unwrap_or(false);
        if let Some(pixels) = self.recovery.as_ref().and_then(|r| r.get(id.0)).filter(|_| !volatile) {
            pixels.rgba.patch(tw, x, y, w, h, rgba);
        }
        unsafe {
            gl::BindTexture(gl::TEXTURE_2D, *tex);
            gl::PixelStorei(gl::UNPACK_ALIGNMENT, 1);
            gl::TexSubImage2D(
                gl::TEXTURE_2D,
                0,
                x as i32,
                y as i32,
                w as i32,
                h as i32,
                gl::RGBA,
                gl::UNSIGNED_BYTE,
                rgba.as_ptr() as *const std::ffi::c_void,
            );
        }
    }

    /// Opt in only for static UI sprites, never live frames or scrolling carts.
    pub(crate) fn pack_static_recovery(&self, id: TexId) {
        if let Some(pixels) = self.recovery.as_ref().and_then(|r| r.get(id.0)) {
            RecoveryPixels::schedule(&pixels.rgba);
        }
    }

    /// Framebuffer pixels per canvas unit, e.g. 4/3 on a 960x640 panel.
    pub(crate) fn set_grid(&mut self, fbo: (u32, u32)) {
        self.grid = [fbo.0 as f32 / out_w() as f32, fbo.1 as f32 / OUT_H as f32];
    }

    pub fn source(&self, id: TexId) -> Option<gl::types::GLuint> {
        self.textures.get(id.0).copied()
    }

    pub fn draw(&self, items: &[Draw], quad: &Quad) {
        unsafe {
            gl::Enable(gl::BLEND);
            gl::BlendFunc(gl::SRC_ALPHA, gl::ONE_MINUS_SRC_ALPHA);
            gl::UseProgram(self.prog);
            gl::ActiveTexture(gl::TEXTURE0);
        }
        self.set_span(self.span.get());
        let mut mapped = false;
        // A quad's own corners and texture part; set back after one.
        let mut cornered = false;
        for item in items {
            match *item {
                Draw::Quad { corners: c, uv, .. } => unsafe {
                    gl::Uniform1f(self.u_quad, 1.0);
                    gl::Uniform4f(self.u_uv, uv[0], uv[1], uv[2], uv[3]);
                    gl::Uniform4f(self.u_c01, c[0][0], c[0][1], c[1][0], c[1][1]);
                    gl::Uniform4f(self.u_c23, c[2][0], c[2][1], c[3][0], c[3][1]);
                    cornered = true;
                },
                _ if cornered => unsafe {
                    gl::Uniform1f(self.u_quad, 0.0);
                    gl::Uniform4f(self.u_uv, 0.0, 0.0, 1.0, 1.0);
                    cornered = false;
                },
                _ => {}
            }
            let (x, y, w, h, tex, colour, turn) = match *item {
                Draw::Ink(map) => {
                    self.ink.set(map);
                    if let Some(map) = map {
                        unsafe {
                            gl::Uniform3f(self.u_paper, map.paper[0], map.paper[1], map.paper[2]);
                            gl::Uniform3f(self.u_ink, map.ink[0], map.ink[1], map.ink[2]);
                        }
                    }
                    continue;
                }
                Draw::Span(span) => {
                    self.span.set(span);
                    self.set_span(span);
                    continue;
                }
                Draw::Rect { x, y, w, h, colour } => (x, y, w, h, self.white, colour, 0.0),
                Draw::Tex {
                    x,
                    y,
                    w,
                    h,
                    tex,
                    alpha,
                } => match self.textures.get(tex.0) {
                    Some(t) => {
                        let size = self.sizes.get(tex.0).copied().unwrap_or((0, 0));
                        let (x, y, w, h) = if self.continuous_textures.get(tex.0).copied().unwrap_or(false) {
                            (x,y,w,h)
                        } else { on_grid([x, y, w, h], size, self.grid) };
                        (x, y, w, h, *t, [1.0, 1.0, 1.0, alpha], 0.0)
                    }
                    None => continue,
                },
                Draw::Turned {
                    x,
                    y,
                    w,
                    h,
                    tex,
                    alpha,
                    turn,
                } => match self.textures.get(tex.0) {
                    Some(t) => (x, y, w, h, *t, [1.0, 1.0, 1.0, alpha], turn),
                    None => continue,
                },
                Draw::Quad { tex, alpha, .. } => match self.textures.get(tex.0) {
                    Some(t) => (0.0, 0.0, 1.0, 1.0, *t, [1.0, 1.0, 1.0, alpha], 0.0),
                    None => continue,
                },
                Draw::Game | Draw::Shot { .. } => continue,
            };
            // Recolour text and normal sprites, but never a cast shadow.
            // In particular a light paper value must not turn its black
            // coverage white during the missing-card and Cart Studio fades.
            let map = self.ink.get().is_some() && match *item {
                Draw::Tex { tex, .. } | Draw::Turned { tex, .. } | Draw::Quad { tex, .. } =>
                    !self.shadow_textures.get(tex.0).copied().unwrap_or(false),
                _ => false,
            };
            if map != mapped {
                mapped = map;
                unsafe { gl::Uniform1f(self.u_map, if map { 1.0 } else { 0.0 }) };
            }
            let (cos, sin) = if turn == 0.0 {
                (1.0, 0.0)
            } else {
                (turn.cos(), turn.sin())
            };
            unsafe {
                gl::BindTexture(gl::TEXTURE_2D, tex);
                gl::Uniform4f(self.u_rect, x, y, w, h);
                gl::Uniform2f(self.u_turn, cos, sin);
                gl::Uniform4f(self.u_colour, colour[0], colour[1], colour[2], colour[3]);
            }
            quad.draw();
        }
        if mapped {
            unsafe { gl::Uniform1f(self.u_map, 0.0) };
        }
        if cornered {
            unsafe {
                gl::Uniform1f(self.u_quad, 0.0);
                gl::Uniform4f(self.u_uv, 0.0, 0.0, 1.0, 1.0);
            }
        }
        if self.span.get().is_some() {
            self.set_span(None);
        }
        unsafe { gl::Disable(gl::BLEND) };
    }

    fn set_span(&self, span: Option<Span>) {
        let [l, r, fl, fr] = span.map_or(SPAN_ALL, |s| {
            [s.left, s.right, s.feather_left.max(0.01), s.feather_right.max(0.01)]
        });
        unsafe { gl::Uniform4f(self.u_span, l, r, fl, fr) };
    }

    /// Every list starts with its textures drawn as they are.
    pub(crate) fn reset_ink(&self) {
        self.ink.set(None);
        self.span.set(None);
    }
}

/// A texture shown at its own size lands on whole framebuffer pixels, so
/// a face rendered for the panel stays 1:1 instead of being resampled half a
/// pixel off. Scaled or moving-and-scaled sprites are left alone.
pub fn on_grid(rect: [f32; 4], texels: (u32, u32), grid: [f32; 2]) -> (f32, f32, f32, f32) {
    let [x, y, w, h] = rect;
    let (tw, th) = (texels.0 as f32, texels.1 as f32);
    if grid == [1.0, 1.0] || (w * grid[0] - tw).abs() >= 1.0 || (h * grid[1] - th).abs() >= 1.0 {
        return (x, y, w, h);
    }
    (
        (x * grid[0]).round() / grid[0],
        (y * grid[1]).round() / grid[1],
        tw / grid[0],
        th / grid[1],
    )
}

impl Drop for Sprites {
    fn drop(&mut self) {
        if self.context_lost {
            return;
        }
        unsafe {
            gl::DeleteTextures(self.textures.len() as i32, self.textures.as_ptr());
            gl::DeleteTextures(1, &self.white);
            gl::DeleteProgram(self.prog);
        }
    }
}

#[cfg(test)]
mod grid_tests {
    use super::on_grid;

    #[test]
    fn panel_faces_snap_to_whole_pixels_and_scaled_ones_do_not() {
        let k = [4.0 / 3.0; 2];
        // A 24-unit hint band holding 32 texels, drawn at x = 10.
        let (x, y, w, h) = on_grid([10.0, 7.0, 60.0, 24.0], (80, 32), k);
        assert_eq!(((x * k[0]).round(), (y * k[1]).round()), (13.0, 9.0));
        assert!((x * k[0] - 13.0).abs() < 1e-4 && (w * k[0] - 80.0).abs() < 1e-4);
        assert!((h * k[1] - 32.0).abs() < 1e-4);
        // A 1x texture stretched by 4/3 is not touched.
        assert_eq!(on_grid([10.5, 7.0, 60.0, 24.0], (60, 24), k), (10.5, 7.0, 60.0, 24.0));
        // Upstream's own 720x480 canvas is drawn exactly as before.
        assert_eq!(on_grid([10.4, 7.6, 60.0, 24.0], (60, 24), [1.0; 2]), (10.4, 7.6, 60.0, 24.0));
    }
}
