//! JNI entry points called by MainActivity, plus the EGL recovery test fixture.
use super::*;

/// The same page and selected-row colours for Android-owned forms and Apps.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeMenuPalette(
    _env: *mut c_void, _activity: *mut c_void,
) -> jni::sys::jlong {
    let rgb = |c: [u8; 3]| (u64::from(c[0]) << 16) | (u64::from(c[1]) << 8) | u64::from(c[2]);
    ((rgb(menu_style::menu_ground_rgb()) << 24) | rgb(menu_style::pill_rgb())) as i64
}

/// The menus' dark text in Light and Original (RGB), or -1 for white.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeMenuDarkInk(
    _env: *mut c_void, _activity: *mut c_void,
) -> jni::sys::jint {
    menu_style::palette().and_then(|p| p.ink)
        .map_or(-1, |c| (i32::from(c[0]) << 16) | (i32::from(c[1]) << 8) | i32::from(c[2]))
}

// The primitive JNI ABI is sufficient for this stage; no Java objects are touched.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSurfaceCreated(
    _env: *mut c_void,
    _activity: *mut c_void,
) -> u8 {
    ENGINE.with(|holder| {
        let started = Instant::now();
        FIRST_FRAME_SINCE.store(uptime_ms(), Ordering::Release);
        LIBRARY_UPDATE_SAFE.store(false, Ordering::Release);
        if let Some(engine) = holder.borrow_mut().as_mut() {
            // GLSurfaceView calls this on its existing owner thread after EGL
            // context recreation. Do not reload a core, auto-state or settings.
            AUDIO.lock().unwrap_or_else(|e| e.into_inner()).clear();
            let result = engine.gpu.restore_after_context_loss(&AndroidSurface { size: engine.size });
            if let Err(error) = result {
                crate::log_warn(&format!("graphics recovery failed; session retained: {error}"));
                return 0;
            }
            // The game's last frame at its own size (a home console's, or
            // PokeDaisy's canvas): not read as the 240x160 GBA canvas.
            if let Some(session) = engine.game.as_ref() {
                let size = session.frame_size();
                if size == (slot_retro::GBA_W, slot_retro::GBA_H) && session.display_aspect() <= 0.0 {
                    engine.gpu.upload_game(session.frame());
                } else {
                    engine.gpu.upload_game_sized(session.frame(), size);
                }
            }
            // Shelf labels keep no CPU copy: drawn again from the face cache.
            engine.faces_after_context_loss();
            engine.last = Instant::now();
            engine.game_accum = 0.0;
            engine.ra_clock.reset();
            engine.ra_sync_steps.reset();
            crate::game::log_launch_timing(&format!(
                "Graphics recovered in {}ms; retained UI pixels={} bytes",
                started.elapsed().as_millis(), engine.gpu.recovery_bytes()));
            return 1;
        }
        RA_STATUS_KEY.store(u64::MAX, Ordering::Release);
    *RA_STATUS.lock().unwrap_or_else(|e| e.into_inner()) = None;
        RA_NOTICES.lock().unwrap_or_else(|e| e.into_inner()).clear();
        *RA_INDICATORS.lock().unwrap_or_else(|e| e.into_inner()) = None;
        RA_SURFACE_VISIBLE.store(false, Ordering::Release);
        SHELF_TOAST_ALLOWED.store(false, Ordering::Release);
        *SHELF_TOAST_REQUEST.lock().unwrap_or_else(|e| e.into_inner()) = None;
        PLAYING.store(false, Ordering::Release);
        CAROUSEL_QUIET.store(false, Ordering::Release);
        *WARM_ROM_URI.lock().unwrap_or_else(|e|e.into_inner()) = None;
        SAMPLE_RATE.store(0, Ordering::Release);
        let (version, snapshot) = {
            let state = LIBRARY.lock().unwrap_or_else(|err| err.into_inner());
            (state.version, state.entries.clone())
        };
        match Engine::new(version, snapshot.as_deref().map(|v| v.as_slice())) {
            Ok(engine) => {
                *holder.borrow_mut() = Some(engine);
                LIBRARY_UPDATE_SAFE.store(true, Ordering::Release);
                crate::game::log_launch_timing(&format!(
                    "Cold renderer ready in {}ms", started.elapsed().as_millis()));
                1
            }
            Err(error) => {
                crate::log_warn(&format!("OpenGL renderer initialization failed: {error}"));
                0
            }
        }
    })
}

/// All four presenter lifecycle calls run on the same persistent owner as Engine.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeGraphicsReady(
    _env: *mut c_void, _activity: *mut c_void,
) -> u8 {
    ENGINE.with(|holder| holder.borrow().as_ref().is_some_and(|e| e.gpu.graphics_ready()) as u8)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeGraphicsContextLost(
    _env: *mut c_void, _activity: *mut c_void,
) {
    ENGINE.with(|holder| {
        if let Some(engine) = holder.borrow_mut().as_mut() { engine.gpu.abandon_context(); }
    });
    LIBRARY_UPDATE_SAFE.store(false, Ordering::Release);
    AUDIO.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativePresentationResume(
    _env: *mut c_void, _activity: *mut c_void,
) {
    ENGINE.with(|holder| {
        if let Some(engine) = holder.borrow_mut().as_mut() {
            engine.last = Instant::now();
            engine.game_accum = 0.0;
            engine.ra_clock.reset();
            engine.ra_sync_steps.reset();
            engine.perf_last = Instant::now();
            engine.perf_rendered = 0;
            engine.perf_emulated = 0;
            engine.perf_catchup = 0;
            engine.perf_step0 = 0;
            engine.perf_step1 = 0;
            engine.perf_step_multi = 0;
        }
    });
    AUDIO.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeRendererShutdown(
    _env: *mut c_void, _activity: *mut c_void, context_current: u8,
) {
    ENGINE.with(|holder| {
        let mut engine = holder.borrow_mut().take();
        if context_current == 0 {
            if let Some(engine) = engine.as_mut() { engine.gpu.abandon_context(); }
        }
        // The normal suspend checkpoint precedes shutdown. Dropping a session
        // does not serialize or save a speculative/poisoned core.
        drop(engine);
    });
    PLAYING.store(false, Ordering::Release);
    SAMPLE_RATE.store(0, Ordering::Release);
    LIBRARY_UPDATE_SAFE.store(false, Ordering::Release);
    AUDIO.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSurfaceChanged(
    _env: *mut c_void,
    _activity: *mut c_void,
    width: i32,
    height: i32,
) {
    ENGINE.with(|holder| {
        if let Some(engine) = holder.borrow_mut().as_mut() {
            engine.size = (width.max(1) as u32, height.max(1) as u32);
        }
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativePollCartLabelUri(
    env: JNIEnv<'_>, _this: JObject<'_>,
) -> jstring {
    let uri = LABEL_PICK_REQUEST.lock().unwrap_or_else(|e| e.into_inner()).take();
    uri.and_then(|s| env.new_string(s).ok())
        .map_or(std::ptr::null_mut(), |s| s.into_raw())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeWallpaperTarget(
    env: JNIEnv<'_>, _this: JObject<'_>,
) -> jstring {
    let target = WALLPAPER_TARGET.lock().unwrap_or_else(|e| e.into_inner()).clone();
    target.and_then(|s| env.new_string(s).ok())
        .map_or(std::ptr::null_mut(), |s| s.into_raw())
}

/// The Screenshot hotkey's PNG, once (null when none is waiting).
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeTakeScreenshot(
    env: JNIEnv<'_>, _this: JObject<'_>,
) -> jni::sys::jbyteArray {
    let png = SCREENSHOT.lock().unwrap_or_else(|e| e.into_inner()).take();
    png.and_then(|bytes| env.byte_array_from_slice(&bytes).ok())
        .map_or(std::ptr::null_mut(), |array| array.into_raw())
}

/// Cart Studio's pictures for the cart it edits: the real label PNG and the
/// logo PNG, either null when Android found none.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeStudioArt(
    mut env: JNIEnv<'_>, _this: JObject<'_>, uri: JString<'_>,
    real: jni::objects::JByteArray<'_>, logo: jni::objects::JByteArray<'_>, kind: jint, name: JString<'_>,
) {
    let Ok(uri) = env.get_string(&uri).map(|s| s.to_string_lossy().into_owned()) else { return };
    let name = env.get_string(&name).map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let mut bytes = |array: &jni::objects::JByteArray<'_>| -> Option<Vec<u8>> {
        if array.is_null() { return None; }
        env.convert_byte_array(array).ok().filter(|b| b.len() <= 16 * 1024 * 1024)
    };
    let real = bytes(&real);
    let logo = bytes(&logo);
    INPUT.lock().unwrap_or_else(|e| e.into_inner())
        .push_back(Input::StudioArt { uri, real, logo, kind, name });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeReloadCartLabel(
    mut env: JNIEnv<'_>, _this: JObject<'_>, uri: JString<'_>,
) {
    if let Ok(uri) = env.get_string(&uri) {
        INPUT.lock().unwrap_or_else(|e| e.into_inner())
            .push_back(Input::ReloadCartLabel {
                uri: uri.to_string_lossy().into_owned()
            });
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeReloadVisualAssets(
    _env: *mut c_void,
    _activity: *mut c_void,
) {
    INPUT.lock().unwrap_or_else(|e| e.into_inner()).push_back(Input::ReloadVisuals);
}

/// A library update being read on a worker (Engine::prepare_library).
struct LibraryJob {
    version: u64,
    /// REFRESH_SHELF's value taken with it: 2, labels came in.
    refresh: u8,
    rx: std::sync::mpsc::Receiver<PreparedLibrary>,
}

static LIBRARY_JOB: Mutex<Option<LibraryJob>> = Mutex::new(None);

/// The worker's library, once ready, taken by the shelves in place; if
/// they cannot (or the worker failed), the whole library is built again.
fn finish_library_job(holder: &std::cell::RefCell<Option<Engine>>) {
    let mut job = LIBRARY_JOB.lock().unwrap_or_else(|e| e.into_inner());
    let Some(pending) = job.as_ref() else { return };
    let prepared = match pending.rx.try_recv() {
        Ok(prepared) => Some(prepared),
        Err(std::sync::mpsc::TryRecvError::Empty) => return,
        Err(std::sync::mpsc::TryRecvError::Disconnected) => None,
    };
    let Some(LibraryJob { version, refresh, .. }) = job.take() else { return };
    drop(job);
    let Some(prepared) = prepared else { RELOAD_ALL.store(true, Ordering::Release); return };
    crate::frame_watch::did(crate::frame_watch::WORK_LIBRARY);
    let mut engine = holder.borrow_mut();
    let Some(engine) = engine.as_mut() else { return };
    if engine.game.is_some() { RELOAD_ALL.store(true, Ordering::Release); return; }
    if engine.update_library_prepared(version, prepared) {
        if refresh == 2 { engine.redraw_faces(); }
    } else {
        RELOAD_ALL.store(true, Ordering::Release);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeDrawFrame(
    env: JNIEnv<'_>,
    activity: JObject<'_>,
    vsync_frame_ns: jni::sys::jlong,
) {
    // A panic must not leave the frame across the JNI boundary (the whole
    // app would stop at once, the game unsaved): the game in play is saved
    // first, what happened is logged, then slot. stops.
    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        draw_frame(env, activity, vsync_frame_ns)
    }));
    if let Err(panic) = run {
        let what = panic.downcast_ref::<&str>().map(|s| s.to_string())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown".into());
        crate::log_warn(&format!("slot. stopped after an error in a frame: {what}"));
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            ENGINE.with(|holder| {
                if let Ok(mut engine) = holder.try_borrow_mut() {
                    if let Some(session) = engine.as_mut().and_then(|e| e.game.as_mut()) {
                        let saved = session.save(false);
                        crate::log_warn(&format!("game saved before stopping: {saved}"));
                    }
                }
            });
        }));
        std::process::abort();
    }
}

fn draw_frame(
    mut env: JNIEnv<'_>,
    activity: JObject<'_>,
    vsync_frame_ns: jni::sys::jlong,
) {
    let frame_at = Instant::now();
    ENGINE.with(|holder| {
        // Even a direct JNI draw must not advance or save while recovery failed.
        if holder.borrow().as_ref().is_some_and(|e| !e.gpu.graphics_ready()) { return; }
        let safe = holder.borrow().as_ref().is_some_and(|e|
            may_apply_library_update(e.game.is_some(), e.inserted, e.awaiting_game)
                // Library > RomM's page waits: a rebuild of an empty shelf
                // would close it under the player (ROM folder chosen there).
                && !matches!(e.overlay, ShelfOverlay::Romm));
        LIBRARY_UPDATE_SAFE.store(safe, Ordering::Release);
        let current = holder.borrow().as_ref().map(|engine| engine.library_version);
        // A library made ready on a worker: the shelf takes it now.
        if safe { finish_library_job(holder); }
        // While a worker reads, the next change waits for it.
        let busy = LIBRARY_JOB.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        let ready = safe && !busy && current.is_some();
        // The slot. folder brought settings, favourites or labels in: the
        // shelf is built again from them (SlotFolder.kt, 2.5).
        let reload = ready && RELOAD_ALL.swap(false, Ordering::AcqRel);
        // The edit mode on or off: the same library, its hidden games kept or not.
        let reshelve = ready && RESHELVE.swap(false, Ordering::AcqRel);
        // The slot. folder brought only labels, favourites, recents or
        // collections: the shelves take them in place (no flash, beta19).
        let refresh = if ready { REFRESH_SHELF.swap(0, Ordering::AcqRel) } else { 0 };
        let updated = if !ready { None } else {
            let state = LIBRARY.lock().unwrap_or_else(|err| err.into_inner());
            if safe && current.is_some_and(|version| version != state.version || reload || reshelve || refresh != 0) {
                Some((state.version, state.entries.clone()))
            } else {
                None
            }
        };
        // The shelves on hand take the update in place: what it reads from
        // the disk is read on a worker, the shelf takes it a frame later
        // (beta21.2: 50 to 80 ms frames at each Shared/Local switch or each
        // collection's Games page left, on the KPA).
        let updated = match updated {
            Some((version, snapshot)) if !reload && holder.borrow().as_ref().is_some_and(|engine|
                engine.game.is_none() && engine.shelves.len() > VIDEO_RACK
                    && (engine.has_library || engine.shelves.iter().any(|s| !s.carts.is_empty()))) => {
                let (tx, rx) = std::sync::mpsc::channel();
                match std::thread::Builder::new().name("slot-library".into())
                    .spawn(move || { let _ = tx.send(Engine::prepare_library(snapshot.as_deref().map(|v| v.as_slice()))); }) {
                    Ok(_) => *LIBRARY_JOB.lock().unwrap_or_else(|e| e.into_inner()) = Some(LibraryJob { version, refresh, rx }),
                    // No worker: the whole library built again next frame.
                    Err(_) => RELOAD_ALL.store(true, Ordering::Release),
                }
                None
            }
            other => other,
        };
        if let Some((version, snapshot)) = updated {
            crate::frame_watch::did(crate::frame_watch::WORK_LIBRARY);
            // Saving an in-progress game on library replacement is mandatory.
            if let Some(engine) = holder.borrow_mut().as_mut() {
                if let Some(mut session) = engine.game.take() { session.save(true); }
            }
            PLAYING.store(false, Ordering::Release);
            SAMPLE_RATE.store(0, Ordering::Release);
            // Preserve each system's selected URI before the Library update
            // destroys the old shelf. Cart Studio changes artwork, not focus.
            // On cold Android launch, the engine may be created before the
            // cached SAF library arrives. Do not overwrite the restored
            // on-disk U2 shelf position with that empty placeholder engine.
            let selected_uris = holder.borrow().as_ref()
                .filter(|engine|engine.shelves.iter().any(|s|!s.carts.is_empty()))
                .map(|engine| (
                    engine.active,
                    engine.shelves.iter().map(|shelf|
                        shelf.carts.get(shelf.index).map(|cart| cart.rom.clone())
                    ).collect::<Vec<_>>(),
                ));
            // Other ROMs: the shelves take them in place, their faces kept.
            let in_place = !reload && holder.borrow_mut().as_mut()
                // An empty list on the cold start's placeholder: nothing to
                // show, so nothing to rebuild (5 s: 2.4.1-beta16 log).
                .is_some_and(|engine| (engine.has_library || engine.shelves.iter().any(|s| !s.carts.is_empty())
                        || snapshot.as_deref().map(|v| v.as_slice()).is_some_and(|games| games.is_empty()))
                    && engine.update_library(version, snapshot.as_deref().map(|v| v.as_slice())));
            // Labels came in: each face on hand drawn again over the old one.
            if in_place && refresh == 2 {
                if let Some(engine) = holder.borrow_mut().as_mut() { engine.redraw_faces(); }
            }
            if !in_place {
                // The page open stays open across a rebuild, Library's own
                // pages (slot. Folder…) included, with its message and the RA
                // card (beta17: the slot. folder's copy ends on its page).
                let library_page = holder.borrow_mut().as_mut().and_then(|engine| {
                    matches!(engine.overlay, ShelfOverlay::Library { .. } | ShelfOverlay::SavesStates { .. }
                        | ShelfOverlay::Menu { .. } | ShelfOverlay::Organizer { .. })
                        .then(|| super::KeptPage::take(engine))
                });
                let kept_card = holder.borrow_mut().as_mut()
                    .map(|engine| (engine.ra_popup.carried(), engine.shelf_toast.take()));
                // Destruct old GL resources on the GL thread before recreating them.
                let size = holder.borrow().as_ref().map(|engine| engine.size).unwrap_or_else(panel_size);
                *holder.borrow_mut() = None;
                match Engine::new(version, snapshot.as_deref().map(|v| v.as_slice())) {
                    Ok(mut engine) => {
                        engine.size = size;
                        if let Some(page) = library_page { page.restore(&mut engine); }
                        if let Some((popups, toast)) = kept_card {
                            engine.ra_popup = popups;
                            engine.shelf_toast = toast;
                        }
                        if let Some((active, uris)) = selected_uris {
                            let active = restore_shelf_focus(&mut engine.shelves, active, &uris);
                            engine.active = super::gba_before_video(&engine.shelves, active);
                        }
                        *holder.borrow_mut() = Some(engine);
                    }
                    Err(error) => crate::log_warn(&format!("could not reload library: {error}")),
                }
            }
        }
        if let Some(engine) = holder.borrow_mut().as_mut() {
            engine.draw(vsync_frame_ns, || {
                // One callback per committed core frame maximum. Never
                // invoke Java while holding the native PCM queue mutex.
                if env.call_method(&activity, "onNativePcmReady", "()V", &[]).is_err() {
                    let _ = env.exception_clear();
                }
            });
            engine.observe_frame_delay(vsync_frame_ns);
            let moment = crate::frame_watch::Moment {
                playing: engine.game.is_some(),
                scrolling: engine.shelves.get(engine.active).is_some_and(|s| s.is_scrolling()),
                menu: !matches!(engine.overlay, ShelfOverlay::None),
                inserting: engine.inserted && engine.game.is_none(),
                ejecting: engine.exiting_screen || (!engine.inserted && engine.progress > 0.0),
            };
            let took = frame_at.elapsed();
            // Which page a slow menu frame showed: named only then, never
            // each frame (beta21.2).
            if moment.menu && took > std::time::Duration::from_millis(17) {
                let name = format!("{:?}", engine.overlay);
                let end = name.find(|c: char| c == ' ' || c == '{' || c == '(').unwrap_or(name.len());
                crate::frame_watch::page(name[..end].to_owned());
            }
            crate::frame_watch::frame(took, moment);
            let now = uptime_ms();
            let since = FIRST_FRAME_SINCE.swap(0, Ordering::AcqRel);
            if since != 0 {
                crate::game::log_launch_timing(&format!(
                    "[{now}] first frame {} ms after the surface came", now - since));
            }
            let last = LAST_FRAME_AT.swap(now, Ordering::AcqRel);
            if last != 0 && now - last > 1_500 {
                crate::game::log_launch_timing(&format!(
                    "[{now}] a frame again after {} ms without any", now - last));
            }
        }
        let now_safe = holder.borrow().as_ref().is_some_and(|e|
            may_apply_library_update(e.game.is_some(), e.inserted, e.awaiting_game)
                // Library > RomM's page waits: a rebuild of an empty shelf
                // would close it under the player (ROM folder chosen there).
                && !matches!(e.overlay, ShelfOverlay::Romm));
        LIBRARY_UPDATE_SAFE.store(now_safe, Ordering::Release);
    });
}

/// The UI only stages library updates while the renderer is idle; the
/// renderer itself independently enforces that invariant before rebuilding.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeCanRefreshLibrary(
    _env: *mut c_void, _activity: *mut c_void,
) -> jboolean {
    if LIBRARY_UPDATE_SAFE.load(Ordering::Acquire) { 1 } else { 0 }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeKey(
    _env: *mut c_void,
    _activity: *mut c_void,
    key: i32,
    pressed: u8,
) {
    INPUT
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .push_back(Input::Key(key, pressed != 0));
}

/// A Retroid's centre key pressed twice (Android's Home) during a game.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeRetroidHome(
    _env: *mut c_void,
    _activity: *mut c_void,
) {
    INPUT
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .push_back(Input::RetroidHome);
}

/// Kotlin reports a compact, predefined library status. The renderer alone
/// owns the typography and START keycap; no Android TextView is overlaid.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSetShelfStatus(
    _env: *mut c_void, _activity: *mut c_void, status: i32,
) {
    let safe = if (0..SHELF_STATUS_TEXT.len() as i32).contains(&status) {
        status as u8
    } else { 0 };
    INPUT.lock().unwrap_or_else(|poison| poison.into_inner())
        .push_back(Input::ShelfStatus(safe));
}

/// The scan's progress, at most ten times a second: carts read of how many,
/// or carts found so far with a total of 0 while the folders are listed.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSetScanProgress(
    _env: *mut c_void, _activity: *mut c_void, done: i32, total: i32,
) {
    INPUT.lock().unwrap_or_else(|poison| poison.into_inner())
        .push_back(Input::ScanProgress(done.max(0) as u32, total.max(0) as u32));
}

/// Kotlin resolves the connected Wi-Fi interface and takes a MulticastLock
/// before handing its IPv4 address to the independent Rust discovery worker.
/// Android's user-visible confirmation for sharing a complete ROM with
/// a trusted KMLB/4 mixed-cartridge peer. AGL never shows dialogs or blocks.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeLinkPeerRomDecision(
    _env: *mut c_void, _activity: *mut c_void, choice: i32,
) {
    INPUT.lock().unwrap_or_else(|e| e.into_inner())
        .push_back(Input::LinkPeerRomConsent(choice));
}

/// Safe short fingerprint derived from an authenticated Ed25519 public key;
/// no peer strings or ROM data reach the Android dialog.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeLinkPeerLabel(
    env: JNIEnv<'_>, _activity: JObject<'_>,
) -> jstring {
    LINK_PEER_LABEL.lock().unwrap_or_else(|e| e.into_inner())
        .as_ref().and_then(|value| env.new_string(value).ok())
        .map_or(std::ptr::null_mut(), |value| value.into_raw())
}

/// Internet Multiplayer: the room-code message the host's share sheet sends.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeLinkShareText(
    env: JNIEnv<'_>, _activity: JObject<'_>,
) -> jstring {
    LINK_SHARE_TEXT.lock().unwrap_or_else(|e| e.into_inner())
        .as_ref().and_then(|value| env.new_string(value).ok())
        .map_or(std::ptr::null_mut(), |value| value.into_raw())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeLinkNetworkReady(
    mut env: JNIEnv<'_>, _this: JObject<'_>, ipv4: JString<'_>,
) {
    if let Ok(value) = env.get_string(&ipv4) {
        INPUT.lock().unwrap_or_else(|e| e.into_inner())
            .push_back(Input::LinkNetworkReady(value.to_string_lossy().into_owned()));
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeLinkNetworkError(
    mut env: JNIEnv<'_>, _this: JObject<'_>, reason: JString<'_>,
) {
    if let Ok(value) = env.get_string(&reason) {
        INPUT.lock().unwrap_or_else(|e| e.into_inner())
            .push_back(Input::LinkNetworkError(value.to_string_lossy().into_owned()));
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeLinkNeedsMulticast(
    _env: *mut c_void, _this: *mut c_void,
) -> jboolean {
    LINK_NEEDS_MULTICAST.load(Ordering::Acquire) as jboolean
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeLinkActive(
    _env: *mut c_void, _this: *mut c_void,
) -> jboolean {
    LINK_ACTIVE.load(Ordering::Acquire) as jboolean
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeHomeNetplayActive(
    _env: *mut c_void, _this: *mut c_void,
) -> jboolean {
    HOME_NETPLAY_ACTIVE.load(Ordering::Acquire) as jboolean
}

/// Called on the GL thread through GLSurfaceView.queueEvent before changing
/// account. The evaluator must drain its final queued frames, atomically store
/// all earned awards and confirm none remain only in RAM.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeRaFlushReady(
    _env: *mut c_void, _activity: *mut c_void,
) -> jboolean {
    ENGINE.with(|holder| {
        let engine = holder.borrow();
        let Some(engine) = engine.as_ref() else { return 1 };
        if engine.game.is_some() || engine.pending_game.is_some() { return 0; }
        match engine.ra_service.as_ref() {
            Some(service) if service.flush_ready() && !service.has_unsaved_awards() => 1,
            Some(_) => 0,
            None => 1,
        }
    })
}

/// Called only through GLSurfaceView.queueEvent AFTER the local flush barrier.
/// The service cannot be dropped until BOTH its evaluator and HTTP worker
/// acknowledge shutdown. Pending/badge/cache files remain untouched.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeRaStopReady(
    _env: *mut c_void, _activity: *mut c_void,
) -> jboolean {
    ENGINE.with(|holder| {
        let mut guard = holder.borrow_mut();
        let Some(engine) = guard.as_mut() else { return 1 };
        if engine.game.is_some() || engine.pending_game.is_some() { return 0 }
        engine.ra_signing_out = true;
        let ready = engine.ra_service.as_ref()
            .is_none_or(slot_achievements::Service::shutdown_ready);
        if ready {
            engine.ra_service.take();
            1
        } else { 0 }
    })
}

/// Account login or app startup: begin RA cache preparation and pending-award
/// retries even when no GBA cartridge has been inserted.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeRaAccountConfigured(
    _env: *mut c_void, _activity: *mut c_void,
) {
    INPUT.lock().unwrap_or_else(|e| e.into_inner())
        .push_back(Input::RaAccountConfigured);
}

/// Full uncompressed GBA/GB/GBC ROM MD5 comes from Android SAF off the GL thread.
/// No ROM bytes or credentials are passed via this JNI boundary.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeRaPrefetchHash(
    mut env: JNIEnv<'_>, _this: JObject<'_>, hash: JString<'_>, console: jint,
) {
    if !slot_achievements::supported_console(console as u32) { return; }
    let Ok(hash) = env.get_string(&hash) else { return };
    let hash = hash.to_string_lossy().into_owned();
    if hash.len() != 32 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return;
    }
    let mut input = INPUT.lock().unwrap_or_else(|e| e.into_inner());
    // Bound the GL input queue if Android is indexing thousands of files.
    if input.len() < 128 { input.push_back(Input::RaPrefetchHash(hash, console as u32)); }
}

/// Wake the RA HTTP worker on Android network reconnection. Do not perform
/// any HTTP, hashing or blocking operation on this callback thread.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeRaNetworkAvailable(
    _env: *mut c_void, _activity: *mut c_void,
) {
    INPUT.lock().unwrap_or_else(|e| e.into_inner())
        .push_back(Input::RaNetworkAvailable);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeExternalReturn(
    _env: *mut c_void, _activity: *mut c_void,
) {
    push(Input::ExternalReturn);
}

/// An Android page opens over a slot. page that must stay behind it (the
/// ROM folder picker over Library > RomM). A flag, not an Input: onPause's
/// nativeResetInput empties the queue before the renderer could read it.
pub(super) static EXTERNAL_BEGIN: AtomicBool = AtomicBool::new(false);

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeExternalBegin(
    _env: *mut c_void, _activity: *mut c_void,
) {
    EXTERNAL_BEGIN.store(true, Ordering::Release);
}

/// A ROM, BIOS or slot. folder was chosen from Library.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeExternalClose(
    _env: *mut c_void, _activity: *mut c_void,
) {
    push(Input::ExternalClose);
}

/// Choreographer pacing experiment: this is only a render-request policy.
/// The underlying libretro emulation budget remains RESPONSIVE (one frame).
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeWarmRomCandidate(
    env: JNIEnv<'_>, _this: JObject<'_>,
) -> jstring {
    WARM_ROM_URI.lock().unwrap_or_else(|e|e.into_inner())
        .clone()
        .and_then(|path|env.new_string(path).ok())
        .map_or(std::ptr::null_mut(),|value|value.into_raw())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeCarouselQuiet(
    _env: *mut c_void, _activity: *mut c_void,
) -> u8 {
    u8::from(CAROUSEL_QUIET.load(Ordering::Acquire))
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeDisplaySyncEnabled(
    _env: JNIEnv<'_>, _this: JObject<'_>,
) -> jboolean {
    if DISPLAY_SYNC.load(Ordering::Acquire) { 1 } else { 0 }
}

/// Bitmask: bit0 carousel idle, bit1 Wi-Fi, bit2 Bluetooth,
/// bit3 integrations. Never query the GL-only Engine from the UI thread.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeShelfIndicatorFlags(
    _env: *mut c_void, _this: *mut c_void,
) -> jint { SHELF_INDICATOR_FLAGS.load(Ordering::Acquire) }

/// Read-only libretro FPS and speculative timing, irrespective of on-screen FPS settings.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeEmulationDiagnostics(
    env: JNIEnv<'_>, _this: JObject<'_>,
) -> jstring {
    EMULATION_DIAGNOSTICS.lock().unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|line| env.new_string(line).ok())
        .map_or(std::ptr::null_mut(), |text| text.into_raw())
}

/// Null when show-FPS is OFF, the game is not running or measurement isn't ready.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativePerformanceStats(
    env: JNIEnv<'_>, _this: JObject<'_>,
) -> jstring {
    PERF_STATUS.lock().unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|text| env.new_string(text).ok())
        .map_or(std::ptr::null_mut(), |text| text.into_raw())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeResetInput(
    _env: *mut c_void,
    _activity: *mut c_void,
) {
    let mut input = INPUT.lock().unwrap_or_else(|poison| poison.into_inner());
    input.clear();
    input.push_back(Input::Reset);
}


#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeCoreForUri(
    mut env: JNIEnv<'_>, _this: JObject<'_>, uri: JString<'_>,
) -> jni::sys::jstring {
    let name = env.get_string(&uri).ok()
        .map(|uri| {
            let uri = uri.to_string_lossy().into_owned();
            let launch = LAUNCH_CORE.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some((_, core)) = launch.filter(|(launched, _)| *launched == uri) {
                return core.as_str();
            }
            let paths=PATHS.lock().unwrap_or_else(|e|e.into_inner()).clone();
            paths.map(|(storage,_)| core_selection::selected(&storage, &uri))
                .unwrap_or(Core::Mgba).as_str()
        }).unwrap_or("mgba");
    env.new_string(name).map_or(std::ptr::null_mut(), |s| s.into_raw())
}

/// A Neo Geo cart's .neo when its game is also a .zip set (Geolith plays
/// it), else "": MainActivity.loadGameFromSaf.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeTwinUri(
    mut env: JNIEnv<'_>, _this: JObject<'_>, uri: JString<'_>,
) -> jni::sys::jstring {
    let twin = env.get_string(&uri).ok()
        .and_then(|uri| crate::library::twin_of(&uri.to_string_lossy()))
        .unwrap_or_default();
    env.new_string(twin).map_or(std::ptr::null_mut(), |s| s.into_raw())
}

/// Readable from the GL renderer without consulting Android preferences.
/// Android persists the opt-in first and then updates this display flag.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSetShareSaves(
    _env: *mut c_void, _this: *mut c_void, enabled: jboolean,
) {
    SHARE_SAVES_ENABLED.store(enabled != 0, Ordering::Release);
    crate::gb_core_switch::set_sharing(enabled != 0);
}

/// The display size, before the first surface: the canvas follows its shape.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSetPanelSize(
    _env: *mut c_void, _this: *mut c_void, width: jint, height: jint,
) {
    let (w, h) = (width.max(0) as u64, height.max(0) as u64);
    PANEL_SIZE.store(w << 32 | h, Ordering::Release);
}

/// Set only after Android's destination-core Save State dialogue has been
/// answered, and consume exactly once at the matching ROM load.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSetNextResumeMode(
    _env: *mut c_void, _this: *mut c_void, mode: jint,
) {
    NEXT_RESUME_MODE.store(if matches!(mode, -1..=1) {mode} else {-1},
        Ordering::Release);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativePollSaveFlush(
    env: JNIEnv<'_>, _this: JObject<'_>,
) -> jni::sys::jstring {
    let item=SAVE_SYNC.lock().unwrap_or_else(|e|e.into_inner()).pop_front();
    match item.and_then(|s|env.new_string(s).ok()) {
        Some(s)=>s.into_raw(),
        None=>std::ptr::null_mut(),
    }
}

// The Activity reads RA messages on its own main thread; it must not
// access the GL-thread-only ENGINE RefCell from Kotlin.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativePollRaNotice(
    env: JNIEnv<'_>, _this: JObject<'_>,
) -> jstring {
    let notice = RA_NOTICES.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
    notice.and_then(|s| env.new_string(s).ok())
        .map_or(std::ptr::null_mut(), |s| s.into_raw())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativePollRaIndicators(
    env: JNIEnv<'_>, _this: JObject<'_>,
) -> jstring {
    let state = RA_INDICATORS.lock().unwrap_or_else(|e| e.into_inner()).take();
    state.and_then(|s| env.new_string(s).ok())
        .map_or(std::ptr::null_mut(), |s| s.into_raw())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeRaSurfaceVisible(
    _env: *mut c_void, _this: *mut c_void,
) -> jboolean { RA_SURFACE_VISIBLE.load(Ordering::Acquire) as jboolean }

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeRaStatus(
    env: JNIEnv<'_>, _this: JObject<'_>,
) -> jstring {
    let state = RA_STATUS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    state.and_then(|s| env.new_string(s).ok())
        .map_or(std::ptr::null_mut(), |s| s.into_raw())
}

/// Metadata is delivered from Android through the existing render-thread queue.
/// No JNI thread may create a texture or mutate the GL-owned Engine directly.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeUpdateStatus(
    mut env: JNIEnv<'_>, _this: JObject<'_>,
    status: jint, installed: JString<'_>, available: JString<'_>, automatic: jboolean,
) {
    let Ok(current) = env.get_string(&installed) else {return;};
    let Ok(candidate) = env.get_string(&available) else {return;};
    let current = current.to_string_lossy().into_owned();
    let candidate = candidate.to_string_lossy().into_owned();
    if current.is_empty() || current.len() > 48 || !current.is_ascii() ||
        candidate.len() > 48 || !candidate.is_ascii() {return;}
    push(Input::UpdateStatus(status.clamp(0,5) as u8,current,candidate,automatic != 0));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativePollUiAction(
    _env: *mut c_void, _this: *mut c_void,
) -> jint {
    UI_ACTION.lock().unwrap_or_else(|e| e.into_inner()).pop_front().unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativePollRumbleStrength(
    _env: *mut c_void, _this: *mut c_void,
) -> jint {
    if !GAME_UNPAUSED.load(Ordering::Acquire) {
        clear_rumble();
        return 0;
    }
    // Low 16 bits: current motor. High 16: strongest transient since poll.
    let peak = RUMBLE_PEAK.swap(0, Ordering::AcqRel);
    let current = RUMBLE_STRENGTH.load(Ordering::Acquire);
    (peak << 16) | current
}

/// Device sensors as a mask: 1 accelerometer, 2 gyroscope, 4 light.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSensorsAvailable(
    _env: *mut c_void, _this: *mut c_void, mask: jint,
) {
    slot_retro::sensors::set_available(mask as u8);
}

/// Sensors the running game switched on, in the same mask.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSensorsWanted(
    _env: *mut c_void, _this: *mut c_void,
) -> jint {
    jint::from(slot_retro::sensors::wanted())
}

/// One Android SensorEvent, raw: m/s², rad/s or lux in `x`, with its
/// monotonic measurement timestamp (nanoseconds since boot).
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSensorEvent(
    _env: *mut c_void, _this: *mut c_void, sensor: jint, x: f32, y: f32, z: f32,
    timestamp_ns: jni::sys::jlong,
) {
    use slot_retro::sensors;
    match sensor as u8 {
        sensors::ACCELEROMETER => sensors::push_accelerometer(x, y, z, timestamp_ns.max(0) as u64),
        sensors::GYROSCOPE => sensors::push_gyroscope(x, y, z),
        sensors::ILLUMINANCE => sensors::push_illuminance(x),
        _ => {}
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativePollCartSfx(
    _env: *mut c_void, _this: *mut c_void,
) -> jint {
    CART_SFX.lock().unwrap_or_else(|e| e.into_inner()).pop_front().unwrap_or(0)
}

fn push(input: Input) {
    INPUT.lock().unwrap_or_else(|e| e.into_inner()).push_back(input);
}

/// Android provides the local clock and device battery to the original Slot footer.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSystemStatus(
    mut env: JNIEnv<'_>, _this: JObject<'_>, clock: JString<'_>,
    percent: jint, charging: jboolean,
) {
    let Ok(clock) = env.get_string(&clock) else { return; };
    let clock = clock.to_string_lossy().into_owned();
    if clock.len() > 16 || !clock.chars().all(|c| c.is_ascii_digit() || c == ':') { return; }
    crate::emulation::set_local_clock(&clock);
    let battery = if (0..=100).contains(&percent) {
        Some(Battery { percent: percent as u8,
            charge: if charging != 0 { Charge::Charging } else { Charge::Discharging } })
    } else { None };
    {
        let mut status = SYSTEM_STATUS.lock().unwrap_or_else(|p| p.into_inner());
        status.clock = clock;
        status.battery = battery;
    }
    SYSTEM_STATUS_REV.fetch_add(1, Ordering::Release);
}

/// Today's date in Android's language, sent just before nativeSystemStatus
/// (which bumps the revision): the closed RG Rotate's clocks show it.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSystemDate(
    mut env: JNIEnv<'_>, _this: JObject<'_>, date: JString<'_>,
) {
    let Ok(date) = env.get_string(&date) else { return; };
    let date = date.to_string_lossy().chars().take(32).collect::<String>();
    SYSTEM_STATUS.lock().unwrap_or_else(|p| p.into_inner()).date = date;
}

/// App-private files directory and nativeLibraryDir (where mGBA is packaged).
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeConfigure(
    mut env: JNIEnv<'_>, _this: JObject<'_>, root: JString<'_>, libraries: JString<'_>,
    is_retroid_pocket_classic: jboolean,
) {
    RPC_DEFAULT_RESPONSIVE.store(is_retroid_pocket_classic != 0, Ordering::Release);
    if let (Ok(root), Ok(libraries)) = (env.get_string(&root), env.get_string(&libraries)) {
        let root = PathBuf::from(root.to_string_lossy().as_ref());
        slot_gfx::set_program_cache(root.join("Cache").join("shader-programs"));
        *PATHS.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((root, PathBuf::from(libraries.to_string_lossy().as_ref())));
    }
}

/// A cart Splore saved to the ROM folder (Pico8Favourites): it came from the
/// player's own PICO-8, so it plays there, unless that is the default already.
/// Its file name, as the library will name the game (library::game_keys).
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativePlayOnPico8(
    mut env: JNIEnv<'_>, _this: JObject<'_>, filename: JString<'_>,
) {
    let Ok(name) = env.get_string(&filename) else { return };
    let name = name.to_string_lossy().trim().to_lowercase();
    if name.is_empty() || name.contains('/') { return; }
    let paths = PATHS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let Some((storage, _)) = paths else { return };
    let key = core_selection::key_of_name(&format!("pico8/{name}"));
    if let Err(error) = slot_store::choose_core(&storage, &key, Platform::Pico8, Core::Pico8) {
        crate::log_warn(&format!("Splore favourite's core not saved: {error}"));
    }
}

/// How the handheld names itself and its Android model, for the About sticker.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSetDevice(
    mut env: JNIEnv<'_>, _this: JObject<'_>, name: JString<'_>, model: JString<'_>,
) {
    let read = |env: &mut JNIEnv<'_>, value: &JString<'_>| env.get_string(value)
        .map(|s| s.to_string_lossy().chars().take(64).collect::<String>())
        .unwrap_or_default();
    let (name, model) = (read(&mut env, &name), read(&mut env, &model));
    *DEVICE_NAME.lock().unwrap_or_else(|e| e.into_inner()) = (name, model);
}

/// A launch request waits for Android (3.2 perf): asked by the GL thread
/// after each frame, so the request is taken at once instead of at the
/// next 100 ms pulse. Nothing is taken here.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeLaunchWaiting(
    _env: JNIEnv<'_>, _this: JObject<'_>,
) -> jni::sys::jboolean {
    let waiting = REQUEST.lock().unwrap_or_else(|e| e.into_inner()).is_some();
    if waiting { jni::sys::JNI_TRUE } else { jni::sys::JNI_FALSE }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativePollLaunchUri(
    env: JNIEnv<'_>, _this: JObject<'_>,
) -> jstring {
    // The last eject's state is still being written: its save is copied on
    // first (SAVE_SYNC), then this launch reads it whole.
    if crate::game::state_writes_pending()
        || !SAVE_SYNC.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
        return std::ptr::null_mut();
    }
    let next = REQUEST.lock().unwrap_or_else(|e| e.into_inner()).take();
    if next.is_some() { crate::frame_watch::handed(); }
    match next.and_then(|v| env.new_string(v).ok()) {
        Some(v) => v.into_raw(), None => std::ptr::null_mut(),
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeGameReady(
    mut env: JNIEnv<'_>, _this: JObject<'_>, uri: JString<'_>, path: JString<'_>,
) {
    if let (Ok(uri), Ok(path)) = (env.get_string(&uri), env.get_string(&path)) {
        push(Input::GameReady {
            uri: uri.to_string_lossy().into_owned(),
            path: path.to_string_lossy().into_owned(),
        });
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeGameError(
    mut env: JNIEnv<'_>, _this: JObject<'_>, uri: JString<'_>, message: JString<'_>,
) {
    if let (Ok(uri), Ok(message)) = (env.get_string(&uri), env.get_string(&message)) {
        push(Input::GameError {
            uri: uri.to_string_lossy().into_owned(),
            message: message.to_string_lossy().into_owned(),
        });
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeExitGame(
    _env: *mut c_void, _this: *mut c_void,
) { push(Input::Exit); }

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSlotButtonReleased(
    _env: *mut c_void, _this: *mut c_void, held: jboolean,
) { push(Input::SlotButtonReleased { held: held != 0 }); }

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeLidCover(
    _env: *mut c_void, _this: *mut c_void, closed: jboolean,
) { push(Input::LidCover(closed != 0, false)); }

/// The lid with no cover animation: the RG Rotate opened out of sleep.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeLidCoverNow(
    _env: *mut c_void, _this: *mut c_void, closed: jboolean,
) { push(Input::LidCover(closed != 0, true)); }

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeRotateSleepState(
    _env: *mut c_void, _this: *mut c_void, state: jint,
) { ROTATE_SLEEP_STATE.store(state.clamp(0, 2) as u8, Ordering::Release); }

/// Settings > Interface > RG Rotate: [dim after s, sleep after s (0 never),
/// black cover with no game, animations].
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeRotateDelays<'a>(
    mut env: JNIEnv<'a>, _this: JObject<'a>,
) -> jni::sys::jintArray {
    let packed = ROTATE_DELAYS.load(Ordering::Acquire);
    let values = [((packed >> 16) & 0x3fff) as i32, (packed & 0xffff) as i32,
        ((packed >> 30) & 1) as i32, ((packed >> 31) & 1) as i32];
    match env.new_int_array(4) {
        Ok(array) => {
            let _ = env.set_int_array_region(&array, 0, &values);
            array.into_raw()
        }
        Err(_) => std::ptr::null_mut(),
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeLidStep(
    _env: *mut c_void, _this: *mut c_void,
) { push(Input::LidStep); }

/// Android's onTrimMemory, on the GL thread: shelf faces away from the
/// selection give their GPU memory back.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeTrimMemory(
    _env: *mut c_void, _this: *mut c_void, level: jint,
) {
    ENGINE.with(|holder| {
        if let Some(engine) = holder.borrow_mut().as_mut() {
            if engine.gpu.graphics_ready() { engine.trim_memory(level); }
        }
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSuspend(
    _env: *mut c_void, _this: *mut c_void,
) {
    ENGINE.with(|holder| {
        if let Some(engine) = holder.borrow_mut().as_mut() { engine.handle(Input::Suspend); }
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeIsPlaying(
    _env: *mut c_void, _this: *mut c_void,
) -> jboolean { PLAYING.load(Ordering::Acquire) as jboolean }

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeGameUnpaused(
    _env: *mut c_void, _this: *mut c_void,
) -> jboolean { GAME_UNPAUSED.load(Ordering::Acquire) as jboolean }

/// slot.'s own volume (#157), 0..=100 %.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeVolumePercent(
    _env: *mut c_void, _this: *mut c_void,
) -> jint { VOLUME_PERCENT.load(Ordering::Acquire) }

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeAudioSpeedPermille(
    _env: *mut c_void, _this: *mut c_void,
) -> jint { AUDIO_SPEED_PERMILLE.load(Ordering::Acquire) }

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeFastAudioSupported(
    _env: *mut c_void, _this: *mut c_void, supported: jboolean,
) {
    FF_AUDIO_SUPPORTED.store(supported != 0, Ordering::Release);
    if supported == 0 { AUDIO.lock().unwrap_or_else(|e| e.into_inner()).clear(); }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSetMgbaLinkRecoveryEnabled(
    _env: *mut c_void, _this: *mut c_void, enabled: jboolean,
) {
    MGBA_CABLE_RECOVERY.store(enabled != 0, Ordering::Release);
    crate::game::log_launch_timing(if enabled != 0 {
        "A12 Link recovery setting: a11"
    } else {
        "A12 Link recovery setting: legacy"
    });
}

/// Diagnostic-only cumulative counters, in this stable order: PCM FIFO
/// overflow events and discarded-old PCM shorts. The GL thread owns
/// libretro; the Android audio thread only reads atomics.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeAudioClockCounters(
    env: JNIEnv<'_>, _this: JObject<'_>,
) -> jlongArray {
    let values: [i64; 2] = [
        AUDIO_FIFO_OVERFLOW_EVENTS.load(Ordering::Relaxed) as i64,
        AUDIO_FIFO_DROPPED_SHORTS.load(Ordering::Relaxed) as i64,
    ];
    let Ok(result) = env.new_long_array(values.len() as i32) else {
        return std::ptr::null_mut();
    };
    let _ = env.set_long_array_region(&result, 0, &values);
    result.into_raw()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeAudioQueuedShorts(
    _env: *mut c_void, _this: *mut c_void,
) -> jint {
    AUDIO.lock().unwrap_or_else(|e| e.into_inner())
        .len().min(i32::MAX as usize) as jint
}

/// RETROARCH pacing: the panel refresh rate, in mHz (0 = unknown).
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSetDisplayRefresh(
    _env: *mut c_void, _this: *mut c_void, millihz: jint,
) { DISPLAY_REFRESH_MILLIHZ.store(millihz.max(0), Ordering::Release); }

/// Frame Pacing NATIVE: the running solo game wants the swap-paced loop.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeRaSwapLoop(
    _env: *mut c_void, _this: *mut c_void,
) -> jboolean { if RA_SWAP_LOOP.load(Ordering::Acquire) { 1 } else { 0 } }

/// RETROARCH pacing: AudioTrack frames waiting to play and the size of its
/// buffer, sampled by the audio worker before each write. Read-only for
/// every other mode.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSetAudioOutputDepth(
    _env: *mut c_void, _this: *mut c_void, queued_frames: jint, capacity_frames: jint,
) {
    AUDIO_OUT_QUEUED_FRAMES.store(queued_frames.max(0), Ordering::Release);
    AUDIO_OUT_CAPACITY_FRAMES.store(capacity_frames.max(0), Ordering::Release);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeAudioSampleRate(
    _env: *mut c_void, _this: *mut c_void,
) -> jint { SAMPLE_RATE.load(Ordering::Acquire) }

/// F9: Kotlin owns a single reused PCM16 buffer for the lifetime of each
/// AudioTrack worker. Copy <=4096 interleaved shorts from the FIFO into a
/// fixed stack array, release AUDIO's mutex, then fill that same Java array.
/// Returning the valid count avoids replaying the unused tail of a short read.
/// No Vec/ShortArray allocation occurs on the normal per-chunk JNI path.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeReadAudioInto(
    env: JNIEnv<'_>, _this: JObject<'_>, out: JShortArray<'_>,
) -> jint {
    let capacity = match env.get_array_length(&out) {
        Ok(length) if length >= 0 => length as usize,
        _ => return -1,
    };
    let mut chunk = [0i16; crate::audio_pcm::PCM_READ_MAX_SHORTS];
    let count = {
        let mut audio = AUDIO.lock().unwrap_or_else(|e| e.into_inner());
        let available = capacity.min(chunk.len());
        crate::audio_pcm::drain_pcm_into(&mut audio, &mut chunk[..available])
    };
    if count > 0 && env.set_short_array_region(&out, 0, &chunk[..count]).is_err() {
        return -1;
    }
    count as jint
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeOrganizerTarget(
    env: JNIEnv<'_>, _this: JObject<'_>,
) -> jstring {
    let target = ORGANIZER_TARGET.lock().unwrap_or_else(|e| e.into_inner()).take();
    target.and_then(|value| env.new_string(value).ok()).map_or(std::ptr::null_mut(), |s| s.into_raw())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeOrganizerRequest(
    mut env: JNIEnv<'_>, _this: JObject<'_>, raw: JString<'_>,
) -> jstring {
    let result = (|| {
        let raw = env.get_string(&raw).ok()?.to_string_lossy().into_owned();
        let root = Engine::recents_root()?;
        Some(crate::organizer::request(&root, &raw)
            .unwrap_or_else(|error| serde_json::json!({"error":error.to_string()})).to_string())
    })().unwrap_or_else(|| serde_json::json!({"error":"Organizer unavailable"}).to_string());
    env.new_string(result).map_or(std::ptr::null_mut(), |s| s.into_raw())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeTryShelfToast(
    mut env: JNIEnv<'_>, _this: JObject<'_>, text: JString<'_>, long: jboolean,
) -> jboolean {
    if !SHELF_TOAST_ALLOWED.load(Ordering::Acquire) { return 0; }
    let Ok(value) = env.get_string(&text) else { return 0; };
    let words: String = value.to_string_lossy().chars()
        .map(|c| if c.is_control() { ' ' } else { c }).take(180).collect();
    if words.trim().is_empty() { return 0; }
    let Ok(mut request) = SHELF_TOAST_REQUEST.try_lock() else { return 0; };
    *request = Some((words, long != 0, Instant::now()));
    1
}

/// A message asked while an Android window was closing (beta16.1): slot.
/// shows it in its own place once its page is back (within 8 s), as a
/// collection's confirmation, never as Android's toast at the bottom.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeQueueShelfToast(
    mut env: JNIEnv<'_>, _this: JObject<'_>, text: JString<'_>, long: jboolean,
) {
    let Ok(value) = env.get_string(&text) else { return };
    let words: String = value.to_string_lossy().chars().map(|c| if c.is_control() { ' ' } else { c }).take(180).collect();
    if words.trim().is_empty() { return; }
    *SHELF_TOAST_REQUEST.lock().unwrap_or_else(|e| e.into_inner()) = Some((words, long != 0, Instant::now()));
}

// Collection confirmation can arrive before the first carousel frame
// after an external dialog. Queue it explicitly instead of falling back
// to an Android toast at the physical screen bottom.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeQueueCollectionToast(
    mut env: JNIEnv<'_>, _this: JObject<'_>, text: JString<'_>,
) {
    let Ok(value)=env.get_string(&text) else{return;};
    let words:String=value.to_string_lossy().chars().map(|c|if c.is_control(){' '}else{c}).take(180).collect();
    if words.trim().is_empty(){return;}
    *SHELF_TOAST_REQUEST.lock().unwrap_or_else(|e|e.into_inner())=Some((words,false,Instant::now()));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativePollMessage(
    env: JNIEnv<'_>, _this: JObject<'_>,
) -> jstring {
    match MESSAGE.lock().unwrap_or_else(|e| e.into_inner()).take().and_then(|v| env.new_string(v).ok()) {
        Some(v) => v.into_raw(), None => std::ptr::null_mut(),
    }
}

/// Real-context fixture used by the session tests. Runs the production JNI
/// surface-created callback, including a failed reconstruction and retry.
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn exercise_session_graphics_recovery(game: GameSession) -> GameSession {
    let surface = slot_gfx::TestEgl::new();
    let mut engine = Engine::new(0, None).unwrap();
    engine.game = Some(game);
    engine.inserted = true;
    engine.game_accum = 42.0;
    let session_address = engine.game.as_ref().unwrap().frame().as_ptr();
    let retained_bytes = engine.gpu.recovery_bytes();
    assert!(retained_bytes > 0);
    let retained = engine.gpu.recovery_fingerprint().unwrap();
    eprintln!("bundled UI recovery pixels: {retained_bytes} bytes");
    ENGINE.with(|holder| *holder.borrow_mut() = Some(engine));
    Java_fyi_slot_konkr_MainActivity_nativeGraphicsContextLost(std::ptr::null_mut(), std::ptr::null_mut());
    assert_eq!(Java_fyi_slot_konkr_MainActivity_nativeGraphicsReady(std::ptr::null_mut(), std::ptr::null_mut()), 0);
    drop(surface);
    let replacement = slot_gfx::TestEgl::new();
    let enable: unsafe extern "system" fn(u32) = unsafe {
        std::mem::transmute(replacement.proc_address("glEnable"))
    };
    unsafe { enable(0xffff_ffff) };
    let create = || Java_fyi_slot_konkr_MainActivity_nativeSurfaceCreated(
        std::ptr::null_mut(), std::ptr::null_mut());
    assert_eq!(create(), 0);
    ENGINE.with(|holder| {
        let mut guard = holder.borrow_mut();
        let e = guard.as_mut().unwrap();
        assert!(!e.gpu.graphics_ready());
        assert_eq!(e.gpu.recovery_fingerprint().unwrap(), retained);
        e.draw(0, || panic!("audio must not advance during failed recovery"));
        assert_eq!(e.game_accum, 42.0);
        assert_eq!(e.game.as_ref().unwrap().frame().as_ptr(), session_address);
    });
    assert_eq!(create(), 1);
    Java_fyi_slot_konkr_MainActivity_nativePresentationResume(std::ptr::null_mut(), std::ptr::null_mut());
    let game = ENGINE.with(|holder| {
        let mut guard = holder.borrow_mut();
        let engine = guard.as_mut().unwrap();
        assert!(engine.gpu.graphics_ready());
        assert_eq!(engine.game_accum, 0.0);
        assert_eq!(engine.gpu.recovery_fingerprint().unwrap(), retained);
        assert_eq!(engine.game.as_ref().unwrap().frame().as_ptr(), session_address);
        engine.game.take().unwrap()
    });
    Java_fyi_slot_konkr_MainActivity_nativeRendererShutdown(std::ptr::null_mut(), std::ptr::null_mut(), 1);
    assert_eq!(Java_fyi_slot_konkr_MainActivity_nativeGraphicsReady(std::ptr::null_mut(), std::ptr::null_mut()), 0);
    game
}

/// A key of an Android input device (a controller). Settings > Controls
/// decides which port it plays on and which slot. button it is. `stick`: a
/// D-pad direction Android made from the left stick.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativePadKey(
    _env: *mut c_void, _activity: *mut c_void,
    device: i32, key: i32, pressed: u8, stick: u8,
) {
    INPUT.lock().unwrap_or_else(|poison| poison.into_inner())
        .push_back(Input::PadKey { device, code: key, pressed: pressed != 0, stick: stick != 0 });
}

/// A controller key as slot.'s menus read it (Settings > Controls), for
/// Android's own pages: Apps, slot.'s dialogs, the RetroAchievements account.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_SlotKeys_nativeMenuKey(
    _env: *mut c_void, _class: *mut c_void, device: i32, key: i32,
) -> i32 {
    super::controls_ui::menu_key(device, key)
}

/// Every controller connected now, as JSON: [{"id","name","fp"}].
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeControllers(
    mut env: JNIEnv<'_>, _this: JObject<'_>, json: JString<'_>,
) {
    if let Ok(value) = env.get_string(&json) {
        let devices = crate::controls::devices(&value.to_string_lossy());
        INPUT.lock().unwrap_or_else(|e| e.into_inner()).push_back(Input::Controllers(devices));
    }
}

// ---------------------------------------------------------------------------
// Library > RomM (runtime/romm.rs, RommPage.kt).

/// The page's next request to Android, or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativePollRommRequest(
    env: JNIEnv<'_>, _this: JObject<'_>,
) -> jstring {
    let request = romm::ROMM_REQUEST.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
    request.and_then(|s| env.new_string(s).ok())
        .map_or(std::ptr::null_mut(), |s| s.into_raw())
}

/// The server's games: [{id, platform, title, label}].
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeRommCatalog(
    mut env: JNIEnv<'_>, _this: JObject<'_>, json: JString<'_>,
) {
    let Ok(text) = env.get_string(&json).map(|s| s.to_string_lossy().into_owned()) else { return };
    match serde_json::from_str::<Vec<romm::RommEntry>>(&text) {
        Ok(entries) => push(Input::RommCatalog(entries)),
        Err(error) => push(Input::RommStatus(1, format!("RomM's list wasn't understood ({error}).")
            .chars().take(100).collect())),
    }
}

/// One game again, with its header read from the server: {id, platform,
/// title, label, code, gb_title, gb_code, gb_japan, gb_cgb_flag}.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeRommHeader(
    mut env: JNIEnv<'_>, _this: JObject<'_>, json: JString<'_>,
) {
    let Ok(text) = env.get_string(&json).map(|s| s.to_string_lossy().into_owned()) else { return };
    if let Ok(entry) = serde_json::from_str::<romm::RommEntry>(&text) {
        push(Input::RommHeader(entry));
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeRommStatus(
    mut env: JNIEnv<'_>, _this: JObject<'_>, kind: jint, text: JString<'_>,
) {
    let text = env.get_string(&text).map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    push(Input::RommStatus(kind, text));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeRommLabel(
    _env: *mut c_void, _this: *mut c_void, id: jni::sys::jlong,
) {
    push(Input::RommLabel(id));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeRommProgress(
    _env: *mut c_void, _this: *mut c_void, done: jint, total: jint, percent: jint,
) {
    push(Input::RommProgress(done, total, percent));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeRommDownloaded(
    _env: *mut c_void, _this: *mut c_void, id: jni::sys::jlong, ok: jboolean,
) {
    push(Input::RommDownloaded(id, ok != 0));
}

// ---------------------------------------------------------------------------
// L2 + R2 held on the carousel: a game to delete (carousel_delete.rs).

/// The next game's URI to delete, or null.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativePollDeleteRequest(
    env: JNIEnv<'_>, _this: JObject<'_>,
) -> jstring {
    let request = carousel_delete::DELETE_REQUEST.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
    request.and_then(|s| env.new_string(s).ok())
        .map_or(std::ptr::null_mut(), |s| s.into_raw())
}

/// Android's answer: the ROM file was deleted, or not.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeGameDeleted(
    mut env: JNIEnv<'_>, _this: JObject<'_>, uri: JString<'_>, ok: jboolean,
) {
    let uri = env.get_string(&uri).map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    push(Input::GameDeleted(uri, ok != 0));
}

/// Library > RomM's filters: {search, region, official, hide_shelf, favorites}.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeRommFilter(
    mut env: JNIEnv<'_>, _this: JObject<'_>, json: JString<'_>,
) {
    let Ok(text) = env.get_string(&json).map(|s| s.to_string_lossy().into_owned()) else { return };
    if let Ok(filter) = serde_json::from_str::<romm::RommFilter>(&text) {
        push(Input::RommFilter(filter));
    }
}

/// A finger on the screen (runtime/touch.rs): `action` 0 down, 1 move,
/// 2 up, 3 cancel; `x` and `y` from 0 to 1 across the view; Android's event
/// time in milliseconds.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeTouch(
    _env: *mut c_void, _this: *mut c_void, action: i32, x: f32, y: f32, ms: i64,
) {
    if !(0..=3).contains(&action) || !x.is_finite() || !y.is_finite() { return; }
    push(Input::Touch(action as u8, x.clamp(0.0, 1.0), y.clamp(0.0, 1.0), ms));
}

/// The update's download, 0 to 100 % (About shows DOWNLOADING 42%).
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeUpdateProgress(
    _env: *mut c_void, _this: *mut c_void, percent: i32,
) {
    push(Input::UpdateProgress(percent.clamp(0, 100) as u8));
}

/// A game's portable name (library::game_key), for GameKeys.kt.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_GameKeys_nativeGameKey(
    mut env: JNIEnv<'_>, _class: JObject<'_>, uri: JString<'_>,
) -> jni::sys::jstring {
    let Ok(uri) = env.get_string(&uri) else { return std::ptr::null_mut() };
    let name = crate::library::game_key(&uri.to_string_lossy());
    env.new_string(name).map_or(std::ptr::null_mut(), |s| s.into_raw())
}

/// A RetroAchievements popup to draw (beta16): Android's notice as JSON.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeRaPopup(
    mut env: JNIEnv<'_>, _this: JObject<'_>, raw: JString<'_>,
) {
    let Ok(raw) = env.get_string(&raw).map(|s| s.to_string_lossy().into_owned()) else { return };
    if raw.len() > 8 * 1024 { return; }
    if let Ok(notice) = serde_json::from_str::<super::ra_popup::Notice>(&raw) {
        super::ra_popup::RA_POPUP_IN.lock().unwrap_or_else(|e| e.into_inner())
            .push_back(super::ra_popup::PopupMsg::Show(notice));
    }
}

/// An unlock RetroAchievements has confirmed: its mark turns to synced.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeRaPopupAck(
    _env: *mut c_void, _this: *mut c_void, id: i64,
) {
    super::ra_popup::RA_POPUP_IN.lock().unwrap_or_else(|e| e.into_inner())
        .push_back(super::ra_popup::PopupMsg::Ack(id));
}

/// Menu > RetroAchievements' Progress and Challenges switches (beta16).
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSetRaIndicatorPrefs(
    _env: *mut c_void, _this: *mut c_void, progress: u8, challenges: u8,
) {
    super::ra_popup::RA_SHOW_PROGRESS.store(progress != 0, Ordering::Release);
    super::ra_popup::RA_SHOW_CHALLENGES.store(challenges != 0, Ordering::Release);
}

/// The game is gone: its start notice leaves, unlocks stay.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeRaPopupDismissLaunch(
    _env: *mut c_void, _this: *mut c_void,
) {
    super::ra_popup::RA_POPUP_IN.lock().unwrap_or_else(|e| e.into_inner())
        .push_back(super::ra_popup::PopupMsg::DismissLaunch);
}

/// Where the slot. folder is (Library's first row): 0 none, 1 internal
/// storage, 2 SD card.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSetSlotFolder(
    _env: *mut c_void, _this: *mut c_void, place: i32,
) {
    SLOT_FOLDER.store(place.clamp(0, 2) as u8, Ordering::Release);
}

/// The slot. folder's first copy, as Library shows it: 0-100, -1 none.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSetSlotFolderCopy(
    _env: *mut c_void, _this: *mut c_void, percent: i32,
) {
    SLOT_FOLDER_COPY.store(percent.clamp(-1, 101), Ordering::Release);
}

/// The slot. folder's copy brought the player's overlays and shaders in
/// (after a launch's copy, or Refresh Library's): the menus list them now.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeLooksArrived(
    _env: *mut c_void, _this: *mut c_void,
) {
    LOOKS_ARRIVED.store(true, Ordering::Release);
}

/// Whether the handheld has a touchscreen (beta41).
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSetHasTouchscreen(
    _env: *mut c_void, _this: *mut c_void, has: u8,
) {
    HAS_TOUCHSCREEN.store(has != 0, Ordering::Release);
}

/// The player answered a window before the game, after `ms` (beta39): the
/// insertion's line leaves it out.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeLaunchAsked(
    _env: *mut c_void, _this: *mut c_void, ms: i64,
) {
    crate::frame_watch::asked(ms.max(0) as u128);
}

/// The task pill's tasks (beta39), most important first: a line each,
/// "kind<TAB>progress<TAB>words"; empty when nothing runs. Sent only when
/// it changes.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSetTaskPill(
    mut env: JNIEnv<'_>, _this: JObject<'_>, spec: JString<'_>,
) {
    let Ok(spec) = env.get_string(&spec) else { return };
    *TASK_PILL.lock().unwrap_or_else(|e| e.into_inner()) = spec.to_string_lossy().into_owned();
    TASK_PILL_REV.fetch_add(1, Ordering::AcqRel);
}

/// Sync Saves with RomM: 0 RomM not connected, 1 off, 2 on.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSetRommSync(
    _env: *mut c_void, _this: *mut c_void, state: i32,
) {
    ROMM_SYNC.store(state.clamp(0, 2) as u8, Ordering::Release);
}

/// Sync States with RomM (3.0): 0 RomM not connected, 1 off, 2 on, 3 off
/// and idle (Sync Saves with RomM is off).
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSetRommStates(
    _env: *mut c_void, _this: *mut c_void, state: i32,
) {
    ROMM_STATES.store(state.clamp(0, 3) as u8, Ordering::Release);
}

/// The ROM folder's SD card isn't in: the shelf greys its carts and
/// won't insert one (Siham 2026-11-16).
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSetRomsMissing(
    _env: *mut c_void, _this: *mut c_void, missing: jboolean,
) {
    ROMS_MISSING.store(missing != 0, Ordering::Release);
}

/// Everything slot. read at start (settings, favourites, labels, controls)
/// changed on disk: build the shelf again from it when no game is on.
static RELOAD_ALL: AtomicBool = AtomicBool::new(false);

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeReloadAll(
    _env: *mut c_void, _this: *mut c_void,
) {
    RELOAD_ALL.store(true, Ordering::Release);
}

/// Only labels (2) or favourites, recents and collections (1) changed on
/// disk: the shelves take them in place, every face kept until drawn again.
static REFRESH_SHELF: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeRefreshShelf(
    _env: *mut c_void, _this: *mut c_void, labels: u8,
) {
    REFRESH_SHELF.fetch_max(if labels != 0 { 2 } else { 1 }, Ordering::AcqRel);
}

/// The bench's end (SlotBench): the shelf's frames since the last line.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeFrameWatchFlush(
    _env: *mut c_void,
    _activity: *mut c_void,
) {
    crate::frame_watch::flush("bench");
}

/// slot.'s native journal for About's X Logs (SlotLog), "epoch-ms|line" each.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeJournal(
    env: JNIEnv<'_>, _this: JObject<'_>,
) -> jstring {
    env.new_string(crate::journal_text()).map_or(std::ptr::null_mut(), |s| s.into_raw())
}

/// Wi-Fi and Bluetooth's width on the status line (canvas pixels): the task
/// pill sits before them (Siham 2026-11-19).
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSetStatusIconsWidth(
    _env: *mut c_void, _this: *mut c_void, width: jint,
) { STATUS_ICONS_W.store(width.clamp(0, 400) as u32, Ordering::Release); }

/// Menu > RetroAchievements' page (beta15): the account and its notices,
/// as JSON from Android ({"user","status","launch","progress","challenges"}).
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeSetRaPage(
    mut env: JNIEnv<'_>, _this: JObject<'_>, raw: JString<'_>,
) {
    let Ok(raw) = env.get_string(&raw).map(|s| s.to_string_lossy().into_owned()) else { return };
    if let Ok(page) = serde_json::from_str::<super::organizer_ui::RaPage>(&raw) {
        *super::organizer_ui::RA_PAGE.lock().unwrap_or_else(|e| e.into_inner()) = Some(page);
    }
}

/// Two fingers on the carousel (beta17): 1 held still, 2 swiped down, 3 up.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeTwoFingers(
    _env: *mut c_void, _this: *mut c_void, gesture: i32,
) {
    TWO_FINGERS.store(gesture.clamp(0, 5) as u8, Ordering::Release);
}

/// Android brought RetroArch's manual states in (after the launch, beta17.1):
/// they become Polaroids on a low-priority thread.
#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeAdoptManualStates(
    _env: *mut c_void, _this: *mut c_void,
) {
    crate::game::adopt_manual_states_later();
}

// Cart share (runtime/cart_share.rs).

fn push_input(input: Input) {
    INPUT.lock().unwrap_or_else(|e| e.into_inner()).push_back(input);
}

fn jstring_of(env: &mut JNIEnv<'_>, text: &str) -> jstring {
    env.new_string(text).map_or(std::ptr::null_mut(), |v| v.into_raw())
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeShareNeedsMulticast(
    _env: *mut c_void, _this: *mut c_void,
) -> jboolean {
    cart_share::SHARE_NEEDS_MULTICAST.load(Ordering::Acquire) as jboolean
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeShareNetworkReady(
    mut env: JNIEnv<'_>, _this: JObject<'_>, ipv4: JString<'_>, name: JString<'_>,
) {
    let ip = env.get_string(&ipv4).map(|v| v.to_string_lossy().into_owned()).unwrap_or_default();
    let name = env.get_string(&name).map(|v| v.to_string_lossy().into_owned()).unwrap_or_default();
    push_input(Input::ShareNetwork(ip, name));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeShareNetworkError(
    mut env: JNIEnv<'_>, _this: JObject<'_>, reason: JString<'_>,
) {
    let reason = env.get_string(&reason).map(|v| v.to_string_lossy().into_owned()).unwrap_or_default();
    push_input(Input::ShareNetworkError(reason));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeShareRomUri(
    mut env: JNIEnv<'_>, _this: JObject<'_>,
) -> jstring {
    let uri = cart_share::SHARE_ROM_URI.lock().unwrap_or_else(|e| e.into_inner()).clone();
    jstring_of(&mut env, &uri)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeShareRomReady(
    mut env: JNIEnv<'_>, _this: JObject<'_>, path: JString<'_>,
) {
    let path = env.get_string(&path).map(|v| v.to_string_lossy().into_owned()).unwrap_or_default();
    push_input(Input::ShareRomReady(path));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeShareImportInfo(
    mut env: JNIEnv<'_>, _this: JObject<'_>,
) -> jstring {
    let info = cart_share::SHARE_IMPORT.lock().unwrap_or_else(|e| e.into_inner()).clone();
    jstring_of(&mut env, &info)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeShareImported(
    mut env: JNIEnv<'_>, _this: JObject<'_>, uri: JString<'_>,
) {
    let uri = env.get_string(&uri).map(|v| v.to_string_lossy().into_owned()).unwrap_or_default();
    push_input(Input::ShareImported(uri));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeShareChoiceText(
    mut env: JNIEnv<'_>, _this: JObject<'_>,
) -> jstring {
    let text = cart_share::SHARE_CHOICE_TEXT.lock().unwrap_or_else(|e| e.into_inner()).clone();
    jstring_of(&mut env, &text)
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_fyi_slot_konkr_MainActivity_nativeShareSaveChoice(
    _env: *mut c_void, _this: *mut c_void, choice: jint,
) {
    push_input(Input::ShareSaveChoice(choice));
}
