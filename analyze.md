# slot. for Android: memory-usage analysis

Repository: https://github.com/Baggio94/slot-for-android
Commit analysed: `ee744b8` (v3.3.1, "chore: signed v3.3.1 release reference")
Method: static reading of the source plus size calculations. Nothing was built, installed or profiled on a device. All MB figures are **calculated estimates**, not measured. Check them with `dumpsys meminfo fyi.slot.konkr` and the app's own `recovery_bytes()` log line before acting on them.

---

## 1. What the app is made of

| Layer | Where | Notes |
|---|---|---|
| Kotlin shell | `android/app/src/main/java/fyi/slot/konkr/` (~85 files, `MainActivity.kt` 5.7k lines) | Menus, SAF/storage, RomM, RetroAchievements overlay, the Apps launcher. Uses `GLSurfaceView` (`SlotPresenter.kt`). |
| Rust engine (JNI `.so`) | `crates/slot-android` (`runtime.rs` 14.4k lines), `slot-ui`, `slot-gfx`, `slot-retro`, `slot-store`, `slot-achievements`, `slot-power` | Draws the whole shelf UI in GLES2. Loads libretro cores with `libloading`. |
| Cores | `cores/` (mgba, gpsp, gambatte, bsnes, genesis_plus_gx, fbneo, geolith, fake08, pokedaisy, pico8real) | Loaded one at a time while a game runs. |
| Art | `assets/` (52 MB, 339 PNG), `crates/slot-ui/assets` (4.5 MB) | About 23 MB of PNG is compiled into the `.so` with `include_bytes!` (179 sites). |

Target panels: KONKR Pocket Advance 960×640 (density 4/3), RG Rotate 720×720, Retroid Pocket Classic, etc. The canvas is 480 rows high, so every full-screen texture is `native_w × native_h` RGBA (≈2.3 MB on the KONKR, ≈6.7 MB on a 1080p panel).

The memory work already done is good: an LRU of cart textures (`CART_TEXTURE_CACHE_CAPACITY = 160`), an LZ4 disk cache of rendered faces (`cart_disk_cache.rs`), LZ4 packing of static recovery copies (`recovery_pixels.rs`), an XOR+LZ4 rewind ring with a 20 MB budget, no rewind for PICO-8, bounded channels for wallpapers and disk writes. The points below are what is still left.

---

## 2. Findings, ranked by expected saving

### F1. Every cart-face texture also lives in CPU RAM, uncompressed (largest)

**Where**
- `slot-android/src/runtime.rs:2451`: `gpu.enable_context_recovery()` is turned on before any texture is made.
- `slot-gfx/src/draw.rs:255-268` (`Sprites::push`): with recovery on, **every** `create_texture` keeps a `RecoveryPixels::new(rgba)` copy.
- `slot-gfx/src/draw.rs:281-285` (`update_texture`): every update allocates a fresh full copy.
- `runtime.rs:51-59` (`FaceTextures for Compositor`): cart faces go through `create_texture` / `update_texture`, so they get copies too.
- `pack_static_recovery` is only called for wallpapers and slot bars (`runtime.rs:2855-2860, 3301, 8752`). The comment at `draw.rs:332` says live cart faces are deliberately **not** packed, so they stay `Stored::Raw`.

**Size.** A GBA face is 360×212 logical, ×4/3 on the KONKR = 480×283 ×4 B ≈ 530 KB. A GB face (312×337 logical) ≈ 730 KB. The LRU holds up to 160 faces (`runtime.rs:296`), and the idle prefetch fills about 136 of them (`CART_IDLE_PREFETCH_CAP = 120` plus priority entries).

| Panel | 160 GBA faces | 160 GB faces |
|---|---|---|
| 960×640 (KONKR) | ≈ 83 MB | ≈ 114 MB |
| 720×720 (RG Rotate) | ≈ 105 MB | ≈ 145 MB |
| 1080p | ≈ 236 MB | ≈ 325 MB |

That is native heap, **on top of** the same amount in GPU/graphics memory. It stays allocated while a game runs, because the LRU is not shrunk when a cart is inserted.

**Why it can go.** The copy exists only to re-upload textures after an EGL context loss. But:
1. `SlotPresenter.kt:11` sets `preserveEGLContextOnPause = true`, so context loss should be rare.
2. Cart faces can already be rebuilt cheaply. `CartRender` reads them back from the LZ4 disk cache on its worker threads (`cart_render.rs:138-143`), and a missing face is simply drawn again.

**Fix (recommended).**
- Add a "volatile" texture kind to `Sprites` (for example `create_texture_volatile` / `update_texture_volatile`) that skips `RecoveryPixels`. Its `TexturePixels` entry holds a zero-size placeholder plus a `volatile: true` flag.
- Use it in `FaceTextures for Compositor` (cart faces, cast shadows from `cartridge_shadow::upload`, clear-cart material layers at `runtime.rs:6292-6300`).
- In `restore_into`, recreate volatile textures as a 1×1 transparent texture. Then in the engine's recovery path (`jni_exports.rs` ~line 40-60): clear `texture_cache`, call `shelf.take_face(i)` for every cached entry, clear `cast_shadows`, and let the normal prefetch request them again from the disk cache. The shelf already draws an empty slot while a face is loading (`frame_watch::labels_frame(uploads, blank)`).
- Expected saving: about **80-145 MB native** on the current target handhelds, more on high-resolution panels.

**Cheaper fallback** if the recovery behaviour must stay byte-for-byte as it is: call `RecoveryPixels::schedule` (LZ4 pack) for faces once the carousel is quiet. Labels compress about 2-4× with LZ4, so this saves about 50-70 % of the figure above for a little background CPU.

### F2. The cart LRU stays full while a game is running

**Where.** `texture_cache` (`runtime.rs:1869`, cap 160) and the per-shelf `faces` vectors are kept during play. The `game.is_some()` branches skip new uploads but never release textures.

**Size.** Up to the same 83-145 MB of GPU memory (plus F1's CPU copy if F1 is not fixed). Meanwhile the libretro core, its save states, the 20 MB rewind ring and shader FBOs (crt-royale, xBR/SABR caches in `lcd_cache.rs`) all need memory too.

**Fix.** When a cart is inserted, shrink the LRU to the active shelf's `on_screen()` ± `CART_LOOK_AHEAD` (≈ 13 faces) plus the pinned entries that the eviction code already respects (flying cart, `leaving`, `label_scene_holds`). Re-grow it after eject with the existing quiet-time prefetch. The disk cache makes refilling cheap. This frees about 70-130 MB during gameplay, which is when Android's low-memory killer is most likely to act.

### F3. 106 slot-bar textures are always uploaded, only 34 are used

**Where.** `runtime.rs:2489-2494`: `home_slot_themes = [0,1,2].map(|_| [(); CONSOLE_SLOTS].map(|_| (upload, upload)))`, with the comment "All themes stay preloaded". That is 3 themes × 17 consoles × 2 (back/front), plus 4 slot. bars.

**Size.** Each band is `native_w × px(58)` RGBA ≈ 288 KB on the KONKR, 367 KB on the Rotate, 822 KB at 1080p. 106 bands ≈ **29 / 37 / 82 MB of GPU memory**, plus their LZ4-packed CPU recovery copies.

**Fix.** Upload only the current `appearance.bar_theme()` (34 textures) and keep the other two as cached PNG bytes. The `StartJob::make_cached` disk cache already exists, so a theme switch costs a disk read and 34 uploads, done one per frame like `poll_shelf_wallpapers`. Saving: two-thirds of the figure above (≈ 19-55 MB GPU).

### F4. One full-screen wallpaper texture per shelf

**Where.** `reload_shelf_wallpapers` / `poll_shelf_wallpapers` (`runtime.rs:3224-3304`). With the default pick (`WallpaperPick::Default` = mosaic, `settings.rs:1133`) every system shelf gets its own mosaic texture. That is up to 15 systems + Recents + Favorites + GBA Video, plus any collections with their own wallpaper. The general wallpaper is one more.

**Size.** 18 × 2.34 MB ≈ **42 MB GPU** on the KONKR (≈ 120 MB at 1080p), plus packed recovery copies.

**Fixes (pick one or combine):**
1. **Upload the mosaic as a 1-byte mask, not RGBA.** A mosaic is "ground + mask × (line − ground)" (`mosaic.rs:1-7`, `mosaic()`). Upload the mask as `GL_LUMINANCE` (GLES2) and blend the two colours in the sprite shader. The shader already has `u_paper`/`u_ink` uniforms for `Draw::Ink`, so this is close to existing code. Halo and Blur work on the mask too, because Halo is already computed on the mask (`mosaic.rs` `look.halo` branch) and Blur on a single channel is equivalent. This gives **4× less** memory per mosaic, and a theme change no longer needs any re-upload.
2. **Keep only nearby shelves resident.** Keep the active shelf and its two neighbours (the L1/R1 targets) and drop the others to `None`, re-making them on demand. The worker already decodes "current shelf first".
3. For opaque photo wallpapers (`WallpaperPick::File`, wood): upload as `GL_RGB`/`UNSIGNED_SHORT_5_6_5`. This halves the size, but check for banding on blurred gradients first.

### F5. Peak RAM while making a mosaic

**Where.** `mosaic.rs::mask()` → `art::decode_png_bytes()` (`art.rs:124-150`). The mask PNGs are 2048×2048 **4-bit greyscale** (verified: bit depth 4, colour type 0). `decode_png_bytes` normalises to 8-bit (`buf`, 4 MB), then expands to RGBA (`rgba`, **16 MB**), and only then does `mask()` keep one channel (`source`, 4 MB). That is about 24 MB live at once, per worker. The "slot-wallpaper-general" and "slot-wallpaper" workers can run together (`reload_wallpaper` → `reload_shelf_wallpapers`). The `Halo` path then adds a full-panel RGBA `glow` buffer just to blur one channel (`mosaic.rs` `let mut glow: Vec<u8> = mask.iter().flat_map(|m| [*m,*m,*m,255])`).

**Fix.**
- Add a `decode_png_gray(bytes) -> (Vec<u8>, w, h)` that keeps the 8-bit greyscale output of `normalize_to_color8()`. That makes the peak 4 MB instead of about 24 MB.
- Make `soften()` / `box_pass()` generic over channel count (`sample::<1>` already exists), so Halo blurs the 1-byte mask directly. That avoids a 4× buffer per mosaic, ≈ 2.3 MB on the KONKR and 6.7 MB at 1080p.

### F6. Process-lifetime decode caches that never shrink

**Where.**
- About 40 `static OnceLock<Vec<u8>>` decode caches in `slot-ui` (`bitmaps.rs:118-349`, `home.rs:156/171`, `backdrop.rs:16-38`). For example, `bitmaps::bezel_gb()` keeps a 720×480 RGBA (1.3 MB) forever.
- `bitmaps::dense_png` (`bitmaps.rs:390-403`): an unbounded `HashMap<(ptr,w,h,scale), Arc<Vec<u8>>>` of panel-density shells, interiors and decals for every mould × clear/opaque.
- `mosaic::CUT` (`mosaic.rs:96`): one panel-sized mask per shelf at the current size. That is 18 × 960×640 ≈ 11 MB, or ≈ 37 MB at 1080p.
- `backdrop::default_background_native()` / `blur_background_native()`: full-panel RGBA kept forever after first use.

These are needed for fast re-rendering while the shelf is in use, but none of them can be released.

**Fix.** Replace the `OnceLock`s that hold large buffers with a small `Mutex<Option<Arc<…>>>` cache that has a `clear()`. Expose one `slot_ui::trim_caches()` that empties `CUT`, `dense_png`, the backdrop caches and the large `bitmaps` caches. Call it from the trim hook in F7 and when a game starts. Everything is rebuilt lazily from the embedded PNG bytes.

### F7. No reaction to Android memory pressure

**Where.** `grep onTrimMemory|onLowMemory|ComponentCallbacks2` finds nothing in `android/app/src/main/java`.

**Fix.** Override `onTrimMemory(level)` in `MainActivity` and forward it to a new JNI call, `nativeTrimMemory(level)`, queued on the GL thread with `SlotPresenter.queueEvent`:
- `TRIM_MEMORY_UI_HIDDEN` (slot. sent to the background, for example while the user opens another app from Apps): shrink the cart LRU to on-screen faces (F2), drop other-theme bands (F3), drop non-neighbour shelf wallpapers (F4), call `slot_ui::trim_caches()` (F6).
- `TRIM_MEMORY_RUNNING_LOW` / `RUNNING_CRITICAL` during a game: also lower the rewind budget (F8) and drop the LCD/shader caches that rebuild every frame anyway.
- On the Kotlin side, clear `AppsActivity.lastIconStates` (static, up to 200 launcher `Drawable.ConstantState`s, `AppsActivity.kt:63, 300-305`) and `RaAchievementOverlay.indicatorCache`.

This matters most when slot. is the **home app** (`SlotHomeActivity`): it stays alive behind every other app, so whatever it holds cuts into the memory those apps can use.

### F8. Rewind ring: fixed 20 MB budget plus full copies

**Where.** `rewind.rs:3` `REWIND_BYTES = 20 MiB`. `Rewind::push` keeps `cur` (a full state copy), a `scratch` XOR buffer the size of a state, and the compressed deltas. `game.rs:1794` sends a freshly allocated `Vec` from `core.serialize()` on every capture. The channel holds up to 4 queued full states (`sync_channel(4)`).

**Size.** 20 MB + about 2-6 full states. That is small for GB/GBA (states of a few hundred KB), but up to several MB for Neo Geo / FBNeo / bsnes states.

**Fix (small gain).**
- Scale the budget by state size or system, for example `clamp(state_len × 64, 4 MiB, 20 MiB)`, and let F7 halve it under pressure.
- Reuse a pooled `Vec` for `serialize()` output (`serialize_into(&mut buf)` if `slot-retro` can provide it), so 60/`REWIND_CAPTURE_FRAMES` allocations per second disappear.
- Lower the channel depth from 4 to 2. It already uses `try_send` and skips captures when full.

### F9. Embedded art inside the `.so` (≈ 23 MB)

**Where.** `include_bytes!` in `mosaic.rs` (18 wallpaper masks, 7.0 MB), `watomsk.rs` (≈ 80 overlay PNGs), `backdrop.rs` (3.1 MB `background_default.png` + blur), `bitmaps.rs`, `home*.rs`, `link` sockets, overlays-3.0.

**Effect.** These are read-only, file-backed pages. They count toward PSS only when touched and the kernel can drop them, so this is **not** a leak. It still makes the library bigger to load and keep mapped, and many assets (the Watomsk overlays for systems not in the library, 1920×1080 RGBA PNGs) are never used on a given device.

**Fix (optional).** Move rarely used sets (Watomsk overlays, overlays-3.0, link-cable art, 3.0 home shells for absent systems) to APK `assets/` and read them through `AAssetManager` (`AASSET_MODE_STREAMING`) when first needed. Keep the always-used shelf art embedded. This lowers the `.so` mapped size and APK-install `extractNativeLibs` disk use (`useLegacyPackaging = true` in `build.gradle.kts` also extracts the `.so` to disk).

### F10. Smaller items

- **`decode_png_bytes` holds two buffers** (`art.rs:131-140`): `buf` (decoder output) and `rgba` (expanded) at the same time. For RGBA sources, `rgba.copy_from_slice(src)` copies an already-RGBA buffer. Return `buf` directly (truncated to `buffer_size()`) when `color_type == Rgba`. That saves one full-image copy per decode, for example 12 MB for `background_default.png` (2160×1440).
- **`Sprites::update_texture` always replaces the recovery copy** (`draw.rs:281-285`). For textures re-rendered every second (clock, battery %, task pill, letter, scan count: `runtime.rs:3458-3618, 9557-9683`) this allocates a new `Arc<[u8]>` on every change. Mark them volatile as in F1. They are rebuilt from text anyway.
- **`CartRender` result channel is unbounded** (`cart_render.rs:69`, `mpsc::channel`). Work is capped at 16 jobs and 2 workers, but finished faces (≈ 0.5-2 MB each) pile up if the GL thread stops draining, for example while a game runs and uploads are skipped. A `sync_channel(4)` bounds it. Workers then block, which is fine because they are background threads.
- **`custom_overlay_faces` / `custom_shader_faces`** (`runtime.rs:7548, 7575`) add one texture per user overlay/shader name and never remove it. This is small, but it grows without limit with a large user folder.
- **`GamePass::last_frame`** (`pipeline.rs:292, 795`) copies every changed frame only to decide whether the upscaler must run. Comparing a 64-bit hash of the frame instead (or the core's frame serial) removes one frame-sized buffer (up to 640×480×4 for home consoles) and a memcmp per frame.
- **`set_bezel`** (`fbo.rs:489-495`) keeps `bezel_pixels` (a full-panel RGBA copy) and builds a second flipped `bottom_up` copy for upload. Flipping in the shader (or UV) removes the temporary.

---

## 3. Suggested order of work

| # | Change | Risk | Expected saving (KONKR → 1080p) |
|---|---|---|---|
| 1 | F1 volatile cart-face textures (no CPU recovery copy) | Medium: needs a context-loss test (the existing `exercise_session_graphics_recovery` test in `jni_exports.rs` is the place) | 80-145 MB → 235-325 MB native |
| 2 | F2 shrink LRU on insert, regrow on eject | Low | 70-130 MB GPU during play |
| 3 | F7 `onTrimMemory` → `nativeTrimMemory` | Low | Lets slot. give memory back as home app |
| 4 | F3 upload only the active bar theme | Low | ≈ 19 → 55 MB GPU |
| 5 | F4.1 mosaic as luminance mask + shader colours | Medium (shader change) | ≈ 31 → 90 MB GPU |
| 6 | F5 grey-only mosaic decode, 1-channel Halo | Low | ≈ 20 MB transient peak per worker |
| 7 | F6 clearable caches + `trim_caches()` | Low | 15-50 MB native, on demand |
| 8 | F8 / F10 small items | Low | a few MB, less allocation churn |

## 4. How to verify each change

1. Baseline on the target handheld: `adb shell dumpsys meminfo fyi.slot.konkr` (look at `Native Heap`, `Graphics`, `GL mtrack`, `TOTAL PSS`) in three states: shelf idle after the prefetch fills (≈ 30 s), shelf after browsing three systems, and in game (GBA and a home console).
2. The app already logs `retained UI pixels=<bytes>` after recovery (`jni_exports.rs:57`). Also log `engine.gpu.recovery_bytes()` and `texture_cache.len()` once the prefetch is idle, to read F1's real number.
3. Repeat after each change. Also force a context loss (rotate the RG Rotate, or background + `am send-trim-memory fyi.slot.konkr RUNNING_CRITICAL`) and check that the faces come back without a crash or a black shelf.
4. Run the repo's checks from `taskfile.yml`: `cargo test -p slot-android --lib`, `cargo test -p slot-android --features runtime-tests --lib`, `cargo test -p slot-gfx --no-default-features --test konkr`, plus `./gradlew :app:testDebugUnitTest :app:assembleDebug`.

## 5. Limits of this analysis

- Static analysis only: no build, no device, no profiler. Sizes come from the constants in the code (`CART_W`, `SEATED_*`, `CART_TEXTURE_CACHE_CAPACITY`, `SLOT_H`, `native_w/h`) and PNG headers, not from measurement.
- GPU memory on Mali/Adreno drivers may be padded or compressed (AFBC/UBWC), so real `Graphics` numbers may differ from width × height × 4.
- Memory used by the libretro cores themselves (C/C++ in `cores/`) was not reviewed. That is upstream code and depends on the core.
