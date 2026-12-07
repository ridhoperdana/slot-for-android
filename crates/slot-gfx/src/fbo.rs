use crate::draw::{Draw, Sprites, TexId};
use crate::grade::blue_light_gain;
use crate::pipeline::GamePass;
use crate::quad::Quad;
use crate::shaders::{BEZEL_FRAG, BLIT_FRAG, BLIT_VERT};
use crate::surface::{blit_rect, GfxError, Surface, OUT_H, out_w};
use std::time::Instant;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EndFrameCpuPhases {
    /// Wall time for geometry/setup, binding the default framebuffer and
    /// preparing/clearing its GL state; includes potential GLES driver waits.
    pub setup_us: u64,
    // Beta14: these five CPU-thread wall timers nest inside setup_us, never
    // additional native callback work. Individual calls can wait on the driver.
    pub geometry_us: u64,
    pub bind_us: u64,
    pub viewport_us: u64,
    pub clear_us: u64,
    pub state_us: u64,
    /// Wall time to submit the final framebuffer quad(s) through GLES.
    pub quad_us: u64,
    /// Optional bezel GL submission wall time (zero without an active bezel).
    pub bezel_us: u64,
}

pub const BACKDROP: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

pub struct Compositor {
    context_lost: bool,
    fbo: gl::types::GLuint,
    tex: gl::types::GLuint,
    size: (u32, u32),
    blit: gl::types::GLuint,
    u_gain: gl::types::GLint,
    u_blit_uv: gl::types::GLint,
    split: Option<f32>,
    gain: [f32; 3],
    shake: f32,
    lift: f32,
    screen: f32,
    quad: Quad,
    game: GamePass,
    sprites: Sprites,
    bezel_prog: gl::types::GLuint,
    u_bezel_gain: gl::types::GLint,
    u_bezel_alpha: gl::types::GLint,
    bezel: Option<gl::types::GLuint>,
    bezel_pixels: Option<(u32, u32, Vec<u8>)>,
}

impl Compositor {
    /// Mark names unusable before destroying a lost/unavailable context.
    /// The host must stop all rendering until restore_after_context_loss succeeds.
    pub fn abandon_context(&mut self) {
        self.context_lost = true;
        self.quad.abandon_context();
        self.game.abandon_context();
        self.sprites.abandon_context();
    }

    pub fn new(surface: &dyn Surface) -> Result<Self, GfxError> {
        crate::gl::load(surface);
        // Own fallible sub-passes before allocating the raw framebuffer names.
        let game = GamePass::new()?;
        let sprites = Sprites::new()?;
        let quad = Quad::new();
        let blit = crate::shaders::program(BLIT_VERT, BLIT_FRAG)?;
        let bezel_prog = match crate::shaders::program(BLIT_VERT, BEZEL_FRAG) {
            Ok(program) => program,
            Err(error) => {
                unsafe { gl::DeleteProgram(blit) };
                return Err(error);
            }
        };
        let tex = crate::gl::texture(out_w(), OUT_H, gl::NEAREST, gl::CLAMP_TO_EDGE, gl::RGBA, None);
        unsafe {
            let mut fbo = 0;
            gl::GenFramebuffers(1, &mut fbo);
            gl::BindFramebuffer(gl::FRAMEBUFFER, fbo);
            gl::FramebufferTexture2D(
                gl::FRAMEBUFFER,
                gl::COLOR_ATTACHMENT0,
                gl::TEXTURE_2D,
                tex,
                0,
            );
            let status = gl::CheckFramebufferStatus(gl::FRAMEBUFFER);
            gl::BindFramebuffer(gl::FRAMEBUFFER, 0);
            if status != gl::FRAMEBUFFER_COMPLETE {
                gl::DeleteFramebuffers(1, &fbo);
                gl::DeleteTextures(1, &tex);
                gl::DeleteProgram(blit);
                gl::DeleteProgram(bezel_prog);
                return Err(GfxError::Framebuffer(status));
            }
            gl::UseProgram(blit);
            gl::Uniform1i(crate::gl::uniform_location(blit, "u_tex"), 0);
            let u_gain = crate::gl::uniform_location(blit, "u_gain");
            let u_blit_uv = crate::gl::uniform_location(blit, "u_uv");
            gl::Uniform4f(u_blit_uv, 0.0, 0.0, 1.0, 1.0);
            gl::UseProgram(bezel_prog);
            gl::Uniform1i(crate::gl::uniform_location(bezel_prog, "u_tex"), 0);
            let u_bezel_gain = crate::gl::uniform_location(bezel_prog, "u_gain");
            let u_bezel_alpha = crate::gl::uniform_location(bezel_prog, "u_alpha");
            gl::Uniform4f(
                crate::gl::uniform_location(bezel_prog, "u_uv"),
                0.0,
                0.0,
                1.0,
                1.0,
            );

            Ok(Compositor {
                context_lost: false,
                fbo,
                tex,
                size: (out_w(), OUT_H),
                blit,
                u_gain,
                u_blit_uv,
                split: None,
                gain: blue_light_gain(0),
                shake: 0.0,
                lift: 1.0,
                screen: 0.0,
                quad,
                game,
                sprites,
                bezel_prog,
                u_bezel_gain,
                u_bezel_alpha,
                bezel: None,
                bezel_pixels: None,
            })
        }
    }

    /// Opt in before creating any interface texture. Game frames remain owned
    /// by the session and must be uploaded again after successful recovery.
    pub fn enable_context_recovery(&mut self) {
        self.sprites.enable_recovery();
    }

    pub fn graphics_ready(&self) -> bool {
        !self.context_lost
    }

    /// Stable fingerprint of all retained recovery pixels and sprite layout.
    /// Physical memory usage may shrink while lossless compression completes.
    #[cfg(feature = "test-support")]
    pub fn recovery_fingerprint(&self) -> Result<u64, String> {
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        self.sprites.hash_recovery(&mut hash)?;
        self.game.hash_recovery(&mut hash);
        self.bezel_pixels.hash(&mut hash);
        Ok(hash.finish())
    }

    pub fn recovery_bytes(&self) -> usize {
        self.sprites.recovery_bytes() + self.game.recovery_bytes() + self.bezel_pixels.as_ref().map_or(0, |p| p.2.len())
    }

    /// The old context MUST have been destroyed. Never deletes its GL names in
    /// the replacement context. On failure CPU state survives for a later retry;
    /// the caller must stop drawing until this method succeeds.
    pub fn restore_after_context_loss(&mut self, surface: &dyn Surface) -> Result<(), GfxError> {
        self.abandon_context();
        let mut fresh = Self::new(surface)?;
        self.sprites.restore_into(&mut fresh.sprites)?;
        self.game.restore_settings_into(&mut fresh.game);
        fresh.fit(self.size);
        fresh.split = self.split;
        fresh.gain = self.gain;
        fresh.shake = self.shake;
        fresh.lift = self.lift;
        fresh.screen = self.screen;
        if let Some((w, h, rgba)) = &self.bezel_pixels {
            fresh.set_bezel(*w, *h, rgba);
        }
        // Check uploads as well as framebuffer/shader creation. A failed
        // allocation must not make the host resume a partially restored UI.
        let error = unsafe { gl::GetError() };
        if error != gl::NO_ERROR {
            return Err(GfxError::Context(format!("recovery GL error: 0x{error:x}")));
        }
        *self = fresh;
        Ok(())
    }

    pub fn upload_game(&mut self, xrgb8888: &[u8]) {
        self.game.upload(xrgb8888);
    }

    /// A frame of any size (home consoles); 240x160 is the usual canvas.
    pub fn upload_game_sized(&mut self, xrgb8888: &[u8], size: (u32, u32)) {
        self.game.upload_sized(xrgb8888, size);
    }

    pub fn set_game_fit(&mut self, fit: crate::Fit) {
        self.game.set_fit(fit);
    }

    /// Where a fitted frame's picture is on the canvas (see GamePass).
    pub fn game_rect(&self) -> Option<[f32; 4]> {
        self.game.game_rect()
    }

    pub fn hud_game_rect(&self) -> Option<[f32; 4]> {
        self.game.hud_game_rect()
    }

    pub fn set_game_top(&mut self, top: bool) {
        self.game.set_top(top);
    }

    /// A home console picture inside a player's overlay hole (a share of
    /// the canvas), or the whole canvas with None.
    pub fn set_game_bounds(&mut self, bounds: Option<([f32; 4], crate::Align)>) {
        self.game.set_bounds(bounds);
    }

    pub fn draw_game(&mut self) {
        self.game.draw(&self.quad);
    }

    pub fn draw_list(&mut self, items: &[Draw]) {
        self.sprites.set_grid(self.size);
        self.sprites.reset_ink();
        let mut from = 0;
        for (i, item) in items.iter().enumerate() {
            match *item {
                Draw::Game => {
                    self.sprites.draw(&items[from..i], &self.quad);
                    self.game.draw(&self.quad);
                }
                Draw::Shot { tex } => {
                    self.sprites.draw(&items[from..i], &self.quad);
                    if let Some(tex) = self.sprites.source(tex) {
                        self.game.draw_still(tex, &self.quad);
                    }
                }
                _ => continue,
            }
            from = i + 1;
        }
        self.sprites.draw(&items[from..], &self.quad);
    }

    pub fn create_texture(&mut self, w: u32, h: u32, rgba: &[u8]) -> TexId {
        self.sprites.create_texture(w, h, rgba)
    }

    /// A physical cast shadow, immune to sprite palette remapping.
    pub fn create_shadow_texture(&mut self, w: u32, h: u32, rgba: &[u8]) -> TexId {
        self.sprites.create_shadow_texture(w, h, rgba)
    }

    pub fn set_texture_continuous(&mut self, id: TexId, continuous: bool) {
        self.sprites.set_texture_continuous(id, continuous);
    }

    pub fn create_texture_nearest(&mut self, w: u32, h: u32, rgba: &[u8]) -> TexId {
        self.sprites.create_texture_nearest(w, h, rgba)
    }

    /// A texture the caller can redraw (cart labels): GPU-only, no CPU
    /// recovery copy. After a context loss it is a 1x1 transparent texture.
    pub fn create_volatile_texture(&mut self, w: u32, h: u32, rgba: &[u8]) -> TexId {
        self.sprites.create_volatile_texture(w, h, rgba)
    }

    pub fn is_volatile(&self, id: TexId) -> bool {
        self.sprites.is_volatile(id)
    }

    /// Free a texture's GPU pixels but keep its id for the next update.
    pub fn release_texture(&mut self, id: TexId) {
        self.sprites.release_texture(id);
    }

    pub fn update_texture(&mut self, id: TexId, w: u32, h: u32, rgba: &[u8]) {
        self.sprites.update_texture(id, w, h, rgba);
    }

    pub fn update_texture_region(&mut self, id: TexId, x: u32, y: u32, w: u32, h: u32, rgba: &[u8]) {
        self.sprites.update_texture_region(id, x, y, w, h, rgba);
    }

    /// Compress the CPU recovery copy of a static sprite asynchronously.
    pub fn pack_static_recovery(&self, id: TexId) {
        self.sprites.pack_static_recovery(id);
    }

    pub fn set_blue_light(&mut self, step: u8) {
        self.gain = blue_light_gain(step);
    }

    pub fn set_screen_effect(&mut self, effect: crate::ScreenEffect) {
        self.game.set_effect(effect);
    }

    /// A coming game's shader compiled ahead (GamePipeline::prepare_effect).
    pub fn prepare_screen_effect(&mut self, effect: crate::ScreenEffect, lcd: crate::LcdEffect) {
        self.game.prepare_effect(effect, lcd);
    }

    pub fn set_colour_correction(&mut self, enabled: bool) {
        self.game.set_colour_correction(enabled);
    }

    pub fn set_picture(&mut self, rect: [f32; 4]) {
        self.game.set_picture(rect);
    }

    pub fn set_paper(&mut self, size: u32, rgba: &[u8]) {
        self.game.set_paper(size, rgba);
    }

    pub fn has_paper(&self) -> bool {
        self.game.has_paper()
    }

    pub fn set_lcd_effect(&mut self, lcd: crate::LcdEffect) {
        self.game.set_lcd_effect(lcd);
    }

    /// Vignette and Curvature of a home console's picture, 0 to 1.
    pub fn set_crt(&mut self, vignette: f32, curvature: f32) {
        self.game.set_crt(vignette, curvature);
    }

    /// Screen > Upscaler (GBA Video carts).
    pub fn set_upscaler(&mut self, upscaler: crate::Upscaler) {
        self.game.set_upscaler(upscaler);
    }

    pub fn upscaler_running(&self) -> crate::Upscaler {
        self.game.upscaler_running()
    }

    /// The context's pending GL error (tests only).
    #[cfg(feature = "test-support")]
    pub fn gl_error(&self) -> u32 {
        unsafe { gl::GetError() }
    }

    pub fn upscaler_runs(&self) -> u64 {
        self.game.upscaler_runs()
    }

    /// Whether crt-royale drew the last frame (false: zfast-crt stood in).
    pub fn crt_royale_running(&self) -> bool {
        self.game.crt_royale_running()
    }

    /// A player's own shader over the game (3.2.3), or none: Err says why
    /// it can't run (the game keeps its own shader then).
    pub fn set_user_shader(&mut self, shader: Option<std::sync::Arc<crate::UserShader>>) -> Result<(), String> {
        self.game.set_user_shader(shader)
    }

    /// Why the player's shader stopped, if it did.
    pub fn user_shader_error(&self) -> Option<String> {
        self.game.user_shader_error()
    }

    /// Whether a player's shader made this frame's picture.
    pub fn user_shader_running(&self) -> bool {
        self.game.user_shader_running()
    }

    pub fn set_light(&mut self, x: f32, y: f32) {
        self.game.set_light(x, y);
    }

    pub fn set_dot_palette(&mut self, colours: [u32; 4]) {
        self.game.set_dot_palette(colours);
    }

    pub fn has_dot_background(&self) -> bool {
        self.game.has_dot_background()
    }

    pub fn set_dot_background(&mut self, size: u32, rgba: &[u8]) {
        self.game.set_dot_background(size, rgba);
    }

    pub fn fit(&mut self, window: (u32, u32)) {
        let size = canvas_size(window);
        if size == self.size {
            return;
        }
        let tex = crate::gl::texture(
            size.0,
            size.1,
            gl::NEAREST,
            gl::CLAMP_TO_EDGE,
            gl::RGBA,
            None,
        );
        unsafe {
            gl::BindFramebuffer(gl::FRAMEBUFFER, self.fbo);
            gl::FramebufferTexture2D(
                gl::FRAMEBUFFER,
                gl::COLOR_ATTACHMENT0,
                gl::TEXTURE_2D,
                tex,
                0,
            );
            gl::BindFramebuffer(gl::FRAMEBUFFER, 0);
            gl::DeleteTextures(1, &self.tex);
        }
        self.tex = tex;
        self.size = size;
    }

    pub fn set_frame_split(&mut self, canvas_y: Option<f32>) {
        self.split = canvas_y;
    }

    pub fn set_frame_lift(&mut self, t: f32) {
        self.lift = t;
    }

    pub fn set_screen_power(&mut self, t: f32) {
        self.screen = t;
        self.game.set_power(t);
    }

    /// Canvas rect the whole 240x160 game texture is drawn to.
    pub fn set_game_area(&mut self, area: [f32; 4]) {
        self.game.set_area(area);
    }

    pub fn set_game_source_rect(&mut self, rect: [f32; 4]) {
        self.game.set_source_rect(rect);
    }

    pub fn set_shake(&mut self, dx: f32) {
        self.shake = dx;
    }

    pub fn read_frame(&self) -> Vec<u8> {
        let (w, h) = self.size;
        let stride = w as usize * 4;
        let mut buf = vec![0u8; stride * h as usize];
        unsafe {
            gl::BindFramebuffer(gl::FRAMEBUFFER, self.fbo);
            gl::PixelStorei(gl::PACK_ALIGNMENT, 1);
            gl::ReadPixels(
                0,
                0,
                w as i32,
                h as i32,
                gl::RGBA,
                gl::UNSIGNED_BYTE,
                buf.as_mut_ptr() as *mut std::ffi::c_void,
            );
        }
        let mut top_down = Vec::with_capacity(buf.len());
        for row in buf.chunks_exact(stride).rev() {
            top_down.extend_from_slice(row);
        }
        top_down
    }

    /// The screen as shown, after end_frame (bezel included), top row first:
    /// a screenshot. Android's own framebuffer, `window` pixels.
    pub fn read_window(&self, window: (u32, u32)) -> Vec<u8> {
        let (w, h) = window;
        let stride = w as usize * 4;
        let mut buf = vec![0u8; stride * h as usize];
        unsafe {
            gl::BindFramebuffer(gl::FRAMEBUFFER, 0);
            gl::PixelStorei(gl::PACK_ALIGNMENT, 1);
            gl::ReadPixels(0, 0, w as i32, h as i32, gl::RGBA, gl::UNSIGNED_BYTE,
                buf.as_mut_ptr() as *mut std::ffi::c_void);
        }
        let mut top_down = Vec::with_capacity(buf.len());
        for row in buf.chunks_exact(stride).rev() {
            // Opaque: what is on screen, never the framebuffer's alpha.
            top_down.extend(row.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2], 255]));
        }
        top_down
    }

    pub fn begin_frame(&mut self) {
        self.game.set_fbo_scale(
            self.size.0 as f32 / out_w() as f32,
            self.size.1 as f32 / OUT_H as f32,
        );
        // LCD Effect caches first, before the canvas is bound.
        self.game.prepare(&self.quad);
        unsafe {
            gl::BindFramebuffer(gl::FRAMEBUFFER, self.fbo);
            gl::Viewport(0, 0, self.size.0 as i32, self.size.1 as i32);
            gl::ClearColor(BACKDROP[0], BACKDROP[1], BACKDROP[2], BACKDROP[3]);
            gl::Clear(gl::COLOR_BUFFER_BIT);
        }
    }

    pub fn set_bezel(&mut self, w: u32, h: u32, rgba: &[u8]) {
        self.bezel_pixels = Some((w, h, rgba.to_vec()));
        let stride = w as usize * 4;
        let mut bottom_up = Vec::with_capacity(rgba.len());
        for row in rgba.chunks_exact(stride).rev() {
            bottom_up.extend_from_slice(row);
        }
        let tex = crate::gl::texture(
            w,
            h,
            gl::LINEAR,
            gl::CLAMP_TO_EDGE,
            gl::RGBA,
            Some(&bottom_up),
        );
        if let Some(old) = self.bezel.replace(tex) {
            unsafe { gl::DeleteTextures(1, &old) };
        }
    }

    pub fn end_frame(&mut self, window: (u32, u32)) {
        self.end_frame_inner(window, None);
    }

    /// Read-only diagnostic, no glFinish/glFlush/fence or extra draw.
    /// Values measure CPU-thread wall time, *not* GPU execution or EGL swap.
    pub fn end_frame_profiled(&mut self, window: (u32, u32)) -> EndFrameCpuPhases {
        let mut phases = EndFrameCpuPhases::default();
        self.end_frame_inner(window, Some(&mut phases));
        phases
    }

    fn end_frame_inner(&mut self, window: (u32, u32), mut profile: Option<&mut EndFrameCpuPhases>) {
        let setup_started = profile.is_some().then(Instant::now);
        let framed = crate::bezel::framed(window);
        let (x, mut y, w, h) = blit_rect(window, self.shake);
        let drop = if framed {
            crate::bezel::lifted_rect(window, self.lift).1
        } else {
            0
        };
        y -= drop;
        if let (Some(started), Some(p)) = (setup_started, profile.as_deref_mut()) {
            p.geometry_us = started.elapsed().as_micros() as u64;
        }

        let bind_started = profile.is_some().then(Instant::now);
        unsafe { gl::BindFramebuffer(gl::FRAMEBUFFER, 0) };
        if let (Some(started), Some(p)) = (bind_started, profile.as_deref_mut()) {
            p.bind_us = started.elapsed().as_micros() as u64;
        }

        let viewport_started = profile.is_some().then(Instant::now);
        unsafe { gl::Viewport(0, 0, window.0 as i32, window.1 as i32) };
        if let (Some(started), Some(p)) = (viewport_started, profile.as_deref_mut()) {
            p.viewport_us = started.elapsed().as_micros() as u64;
        }

        let clear_started = profile.is_some().then(Instant::now);
        unsafe {
            gl::ClearColor(0.0, 0.0, 0.0, 1.0);
            gl::Clear(gl::COLOR_BUFFER_BIT);
        }
        if let (Some(started), Some(p)) = (clear_started, profile.as_deref_mut()) {
            p.clear_us = started.elapsed().as_micros() as u64;
        }

        let state_started = profile.is_some().then(Instant::now);
        unsafe {
            gl::UseProgram(self.blit);
            gl::ActiveTexture(gl::TEXTURE0);
            gl::Uniform3f(self.u_gain, self.gain[0], self.gain[1], self.gain[2]);
            gl::BindTexture(gl::TEXTURE_2D, self.tex);
        }
        if let (Some(started), Some(p)) = (state_started, profile.as_deref_mut()) {
            p.state_us = started.elapsed().as_micros() as u64;
        }
        if let (Some(started), Some(p)) = (setup_started, profile.as_deref_mut()) {
            p.setup_us = started.elapsed().as_micros() as u64;
        }
        let quad_started = profile.is_some().then(Instant::now);
        let cut = self
            .split
            .filter(|_| framed && drop == 0)
            .map(|c| (c * h as f32 / OUT_H as f32).round() as i32)
            .filter(|c| (1..h).contains(c));
        match cut {
            Some(cut) => {
                let ch = h as f32;
                let gap = window.1 as i32 - h;
                let below = h - cut;
                let top = window.1 as i32 - cut;
                self.blit_part(
                    x,
                    top,
                    w,
                    cut,
                    [0.0, below as f32 / ch, 1.0, cut as f32 / ch],
                );
                self.blit_part(x, 0, w, below, [0.0, 0.0, 1.0, below as f32 / ch]);
                let row = (below as f32 + 0.5) / ch;
                self.blit_part(x, below, w, gap, [0.0, row, 1.0, 0.0]);
                unsafe { gl::Uniform4f(self.u_blit_uv, 0.0, 0.0, 1.0, 1.0) };
            }
            None => self.blit_part(x, y, w, h, [0.0, 0.0, 1.0, 1.0]),
        }
        if let (Some(started), Some(p)) = (quad_started, profile.as_deref_mut()) {
            p.quad_us = started.elapsed().as_micros() as u64;
        }
        let Some(bezel) = self.bezel.filter(|_| framed && self.screen > 0.0) else {
            return;
        };
        let bezel_started = profile.is_some().then(Instant::now);
        let alpha = self.screen.clamp(0.0, 1.0);
        unsafe {
            gl::Viewport(0, -drop, window.0 as i32, window.1 as i32);
            gl::UseProgram(self.bezel_prog);
            gl::Uniform3f(self.u_bezel_gain, self.gain[0], self.gain[1], self.gain[2]);
            gl::Uniform1f(self.u_bezel_alpha, alpha);
            gl::BindTexture(gl::TEXTURE_2D, bezel);
            gl::Enable(gl::BLEND);
            gl::BlendFunc(gl::SRC_ALPHA, gl::ONE_MINUS_SRC_ALPHA);
        }
        self.quad.draw();
        unsafe { gl::Disable(gl::BLEND) };
        if let (Some(started), Some(p)) = (bezel_started, profile) {
            p.bezel_us = started.elapsed().as_micros() as u64;
        }
    }
}

impl Compositor {
    fn blit_part(&self, x: i32, y: i32, w: i32, h: i32, uv: [f32; 4]) {
        unsafe {
            gl::Viewport(x, y, w, h);
            gl::Uniform4f(self.u_blit_uv, uv[0], uv[1], uv[2], uv[3]);
        }
        self.quad.draw();
    }
}

/// The framebuffer is the panel's own size, whole multiples included: the
/// interface is drawn at panel density (3x masters, text, SVG), so a 2x or 3x
/// panel (1280x960, 1920x1440) must not get a 1x canvas blown up.
pub fn canvas_size(window: (u32, u32)) -> (u32, u32) {
    let (_, _, w, h) = blit_rect(window, 0.0);
    (w.max(1) as u32, h.max(1) as u32)
}

impl Drop for Compositor {
    fn drop(&mut self) {
        if self.context_lost {
            return;
        }
        unsafe {
            gl::DeleteFramebuffers(1, &self.fbo);
            gl::DeleteTextures(1, &self.tex);
            gl::DeleteProgram(self.blit);
            gl::DeleteProgram(self.bezel_prog);
            if let Some(tex) = self.bezel {
                gl::DeleteTextures(1, &tex);
            }
        }
    }
}
