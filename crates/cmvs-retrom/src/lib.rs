//! Retrom browser Worker runtime for CMVS and CVNS games.
//!
//! Features:
//! - Synchronous Content I/O over `globalThis.cmvsFs` (`SharedArrayBuffer` + `Atomics.wait`).
//! - Pure-Rust `cmvs-audio` software mixer pulling interleaved stereo f32 PCM for both CMVS & CVNS.
//! - Pure-Rust `cmvs-video::TheoraFactory` MGV playback.
//! - WebGPU + WebGL2 (`wgpu::Backends::GL`) GPU compositing with zero-copy CPU fallback.
//! - In-Worker slice coalescing to prevent rapid-click / skip frame drops.
//! - Generic profile/encoding selection with PE header & format-magic fallback.
mod backend;
mod fs;
#[cfg(target_arch = "wasm32")]
mod gpu;
mod profile_detect;

use backend::RetromBackend;
use cmvs_audio::{HostAudioControl, NativeAudio, PcmOutput};
use cmvs_core::{
    MAX_PAYLOAD, TextEncoding,
    host::filesystem::HostFs,
    render::raster::{RgbaImage, ScaleFilter},
    runtime::{FrameBudget, FrameOutcome, RuntimeEvent, SaveStorage},
};
#[cfg(target_arch = "wasm32")]
use cmvs_core::render::raster::RenderScale;
use cmvs_font::font::FontRenderer;
use cmvs_host::{EncodingPolicy, HostSession, KeyBindingPolicy, MovieConfig, SessionConfig};
use fs::WebFs;
use std::{error::Error, path::Path, sync::Arc};
use wasm_bindgen::prelude::*;

const STEPS_PER_SLICE: usize = 8000;
const RAW_IMAGE_CACHE_BYTES: usize = 32 << 20;

fn js_error(error: impl std::fmt::Display) -> JsValue {
    JsValue::from_str(&error.to_string())
}

fn parse_retrom_text_hook(
    bytes: Option<&[u8]>,
) -> Result<Option<Arc<cmvs_font::text_hook::TextHook>>, Box<dyn Error + Send + Sync>> {
    let Some(raw) = bytes.filter(|b| !b.is_empty()) else {
        return Ok(None);
    };
    let hook = cmvs_font::text_hook::TextHook::parse(raw)
        .map_err(|err| format!("CMVS_TEXT_HOOK_INVALID: {err}"))?;
    Ok(Some(Arc::new(hook)))
}

fn parse_encoding_policy(value: &str) -> Result<EncodingPolicy, Box<dyn Error + Send + Sync>> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        return Ok(EncodingPolicy::AutoDefaultShiftJis);
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "shift-jis" | "shift_jis" | "sjis" | "cp932" => {
            Ok(EncodingPolicy::Explicit(TextEncoding::ShiftJis))
        }
        "gbk" | "gb18030" | "cp936" => Ok(EncodingPolicy::Explicit(TextEncoding::Gbk)),
        "utf-8" | "utf8" => Ok(EncodingPolicy::Explicit(TextEncoding::Utf8)),
        other => Err(format!("unsupported text encoding option: {other}").into()),
    }
}

fn encoding_label(encoding: TextEncoding) -> &'static str {
    match encoding {
        TextEncoding::ShiftJis => "shift-jis",
        TextEncoding::Gbk => "gbk",
        TextEncoding::Utf8 => "utf-8",
        _ => "shift-jis",
    }
}

#[wasm_bindgen]
pub struct RetromCommentInput {
    pub id: u32,
    #[wasm_bindgen(getter_with_clone)]
    pub initial: String,
    pub max_chars: u32,
}

#[wasm_bindgen]
pub fn builtin_profiles() -> Vec<String> {
    profile_detect::builtin_profile_ids()
}

#[wasm_bindgen]
pub struct RetromCmvsEngine {
    session: HostSession,
    backend: RetromBackend,
    audio_control: HostAudioControl,
    pcm_output: PcmOutput,
    profile_id: String,
    scale_filter: Option<ScaleFilter>,
    #[cfg(target_arch = "wasm32")]
    anti_aliasing: bool,
    #[cfg(target_arch = "wasm32")]
    render_scale: RenderScale,
    output: [u32; 2],
    paused: bool,
    frame_seq: u64,
    cpu_present: Option<RgbaImage>,
    screenshot_buf: Option<RgbaImage>,
}

#[wasm_bindgen]
impl RetromCmvsEngine {
    #[wasm_bindgen(constructor)]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        font: Vec<u8>,
        profile: &str,
        text_encoding: &str,
        sample_rate: u32,
        scale_filter: Option<String>,
        anti_aliasing: Option<String>,
        render_scale: Option<String>,
        text_hook: Option<Vec<u8>>,
    ) -> Result<RetromCmvsEngine, JsValue> {
        Self::create(
            font,
            profile,
            text_encoding,
            sample_rate,
            scale_filter.as_deref(),
            anti_aliasing.as_deref(),
            render_scale.as_deref(),
            text_hook.as_deref(),
        )
        .map_err(js_error)
    }

    pub fn profile_id(&self) -> String {
        self.profile_id.clone()
    }

    pub fn encoding_name(&self) -> String {
        encoding_label(self.session.encoding).to_owned()
    }

    pub fn width(&self) -> u32 {
        self.backend.size[0]
    }

    pub fn height(&self) -> u32 {
        self.backend.size[1]
    }

    pub fn render_mode(&self) -> u32 {
        self.backend.preferences().render_mode
    }

    pub fn uses_gpu(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        {
            self.backend.gpu.is_some()
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            false
        }
    }

    pub fn gpu_backend(&self) -> String {
        #[cfg(target_arch = "wasm32")]
        {
            self.backend
                .gpu
                .as_ref()
                .map_or("cpu", |gpu| gpu.backend_name())
                .to_owned()
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            "cpu".to_owned()
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub async fn enable_gpu(
        &mut self,
        canvas: web_sys::OffscreenCanvas,
        backend_name: &str,
    ) -> Result<(), JsValue> {
        let kind = gpu::GpuBackendKind::parse(backend_name)
            .ok_or_else(|| js_error(format!("unknown GPU backend: {backend_name}")))?;
        self.backend.gpu = Some(
            gpu::BrowserGpu::new(
                canvas,
                kind,
                self.backend.size,
                self.anti_aliasing,
                self.render_scale,
            )
            .await
            .map_err(js_error)?,
        );
        self.backend.frame = None;
        self.cpu_present = None;
        Ok(())
    }

    #[cfg(target_arch = "wasm32")]
    pub fn disable_gpu(&mut self) {
        self.backend.gpu = None;
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        self.audio_control.set_active(!paused);
        if paused {
            self.session.driver.suspend();
            self.session.input.clear(self.session.runtime.input_mut());
        }
    }

    pub fn render_audio(&mut self, out: &mut [f32]) {
        if self.paused {
            out.fill(0.0);
        } else {
            self.pcm_output.fill_f32(out);
        }
    }

    pub fn set_random_seed(&mut self, seed: u32) {
        self.session.runtime.set_random_seed(seed);
    }

    pub fn set_clock(&mut self, time: &[u16]) -> Result<(), JsValue> {
        let time: [u16; 6] = time
            .try_into()
            .map_err(|_| js_error("expected six save clock fields"))?;
        self.session.runtime.set_save_clock(Box::new(move || time));
        Ok(())
    }

    pub fn needs_input(&self) -> bool {
        self.session.driver.needs_input()
    }

    pub fn cancel_code(&mut self, code: u8) {
        self.session.input.cancel_code(code);
    }

    pub fn release_all_inputs(&mut self) {
        self.session.input.clear(self.session.runtime.input_mut());
    }

    pub fn save_preferences(&mut self) -> Result<bool, JsValue> {
        let display = self.backend.preferences();
        self.session
            .runtime
            .save_preferences(display)
            .map_err(js_error)
    }

    pub fn take_comment_input(&mut self) -> Option<RetromCommentInput> {
        let request = self.backend.comment_input.take_request()?;
        Some(RetromCommentInput {
            id: request.id,
            initial: request.initial,
            max_chars: request.max_chars,
        })
    }

    pub fn comment_input_rect(&self) -> Vec<i32> {
        self.session
            .runtime
            .keyboard_comment_rect()
            .map_or_else(Vec::new, |rect| rect.map(|value| value as i32).to_vec())
    }

    pub fn submit_comment_input(&mut self, id: u32, text: Option<String>) {
        self.backend.comment_input.submit(id, text);
    }

    pub fn uses_custom_scale_filter(&self) -> bool {
        #[cfg(target_arch = "wasm32")]
        let gpu_scaled = self.backend.gpu.is_some() && self.render_scale != RenderScale::Original;
        #[cfg(not(target_arch = "wasm32"))]
        let gpu_scaled = false;
        self.scale_filter.is_some() || gpu_scaled
    }

    pub fn resize_output(&mut self, width: u32, height: u32) {
        #[cfg(target_arch = "wasm32")]
        if let Some(gpu) = &mut self.backend.gpu {
            gpu.invalidate();
        }
        if !self.uses_custom_scale_filter() || width == 0 || height == 0 {
            return;
        }
        #[cfg(target_arch = "wasm32")]
        let texture_limit = self
            .backend
            .gpu
            .as_ref()
            .map_or(u32::MAX, |gpu| gpu.texture_limit());
        #[cfg(not(target_arch = "wasm32"))]
        let texture_limit = u32::MAX;
        let max_pixels = (MAX_PAYLOAD / 4) as u32;
        let pixels = f64::from(width) * f64::from(height);
        let scale = (f64::from(max_pixels) / pixels)
            .sqrt()
            .min(f64::from(texture_limit.min(max_pixels)) / f64::from(width.max(height)))
            .min(1.0);
        self.output =
            [width, height].map(|value| (f64::from(value) * scale).floor().max(1.0) as u32);
    }

    pub fn presentation_size(&self) -> Vec<u32> {
        self.output.to_vec()
    }

    /// Runs cooperative VM slices up to `max_slices` or `max_ms` in one Worker tick so rapid
    /// clicking / skip transitions finish within a single frame instead of timer ping-ponging.
    /// Returns: 0 = budget exhausted, 1 = frame completed, 2 = quit, 3 = inactive.
    #[cfg(target_arch = "wasm32")]
    #[allow(clippy::too_many_arguments)]
    pub async fn step_gpu(
        &mut self,
        delta_ms: u32,
        keys: Vec<u8>,
        x: i32,
        y: i32,
        focused: bool,
        max_slices: u32,
        max_ms: u32,
    ) -> Result<u8, JsValue> {
        if self.paused {
            return Ok(3);
        }
        let start_ms = fs::now_ms();
        let slice_limit = max_slices.max(1);
        for slice in 0..slice_limit {
            let mut budget = FrameBudget::steps(STEPS_PER_SLICE);
            loop {
                let result =
                    self.tick_slice(delta_ms, &keys, [x, y], focused, &mut budget)?;
                if result == 4 {
                    let frame = self
                        .backend
                        .gpu
                        .as_ref()
                        .and_then(|gpu| gpu.frame.as_ref())
                        .ok_or_else(|| js_error("no completed GPU frame"))?;
                    self.backend.frame = Some(
                        frame
                            .read_async_with_yield(fs::yield_ms)
                            .await
                            .map_err(js_error)?,
                    );
                    continue;
                }
                if result == 1 && self.session.runtime.capture_due() {
                    let image = {
                        let gpu = self
                            .backend
                            .gpu
                            .as_mut()
                            .ok_or_else(|| js_error("no completed GPU frame"))?;
                        let capture = gpu.capture.take();
                        let frame = capture
                            .as_ref()
                            .or(gpu.frame.as_ref())
                            .ok_or_else(|| js_error("no completed GPU frame"))?;
                        frame
                            .read_async_with_yield(fs::yield_ms)
                            .await
                            .map_err(js_error)?
                    };
                    self.session
                        .runtime
                        .supply_capture(image)
                        .map_err(js_error)?;
                }
                if result != 0 {
                    return Ok(result);
                }
                break;
            }
            if slice + 1 < slice_limit && fs::now_ms().saturating_sub(start_ms) >= u64::from(max_ms)
            {
                return Ok(0);
            }
        }
        Ok(0)
    }

    /// Synchronous CPU stepping with in-Worker slice coalescing and retained zero-copy buffer.
    #[allow(clippy::too_many_arguments)]
    pub fn step_cpu(
        &mut self,
        delta_ms: u32,
        keys: &[u8],
        x: i32,
        y: i32,
        focused: bool,
        max_slices: u32,
        max_ms: u32,
    ) -> Result<u8, JsValue> {
        if self.paused {
            return Ok(3);
        }
        let start_ms = fs::now_ms();
        let slice_limit = max_slices.max(1);
        for slice in 0..slice_limit {
            let mut budget = FrameBudget::steps(STEPS_PER_SLICE);
            let result = self.tick_slice(delta_ms, keys, [x, y], focused, &mut budget)?;
            if result != 0 {
                return Ok(result);
            }
            if slice + 1 < slice_limit && fs::now_ms().saturating_sub(start_ms) >= u64::from(max_ms)
            {
                return Ok(0);
            }
        }
        Ok(0)
    }

    pub fn frame_seq(&self) -> u64 {
        self.frame_seq
    }

    pub fn frame_width(&self) -> u32 {
        self.cpu_present
            .as_ref()
            .or(self.backend.frame.as_ref())
            .map_or(0, RgbaImage::width)
    }

    pub fn frame_height(&self) -> u32 {
        self.cpu_present
            .as_ref()
            .or(self.backend.frame.as_ref())
            .map_or(0, RgbaImage::height)
    }

    pub fn frame_ptr(&self) -> u32 {
        self.cpu_present
            .as_ref()
            .or(self.backend.frame.as_ref())
            .map_or(0, |frame| frame.pixels().as_ptr() as usize as u32)
    }

    pub fn frame_len(&self) -> u32 {
        self.cpu_present
            .as_ref()
            .or(self.backend.frame.as_ref())
            .map_or(0, |frame| frame.pixels().len() as u32)
    }

    /// Captures the current rendered frame into the retained screenshot buffer (GPU readback or CPU).
    #[cfg(target_arch = "wasm32")]
    pub async fn prepare_screenshot(&mut self) -> Result<bool, JsValue> {
        if let Some(gpu) = &self.backend.gpu {
            if let Some(frame) = gpu.frame.as_ref() {
                let image = frame
                    .read_async_with_yield(fs::yield_ms)
                    .await
                    .map_err(js_error)?;
                self.screenshot_buf = Some(image);
                return Ok(true);
            }
            return Ok(false);
        }
        if let Some(frame) = self.backend.frame.as_ref() {
            self.screenshot_buf = Some(frame.clone());
            return Ok(true);
        }
        Ok(false)
    }

    pub fn screenshot_width(&self) -> u32 {
        self.screenshot_buf.as_ref().map_or(0, RgbaImage::width)
    }

    pub fn screenshot_height(&self) -> u32 {
        self.screenshot_buf.as_ref().map_or(0, RgbaImage::height)
    }

    pub fn screenshot_ptr(&self) -> u32 {
        self.screenshot_buf
            .as_ref()
            .map_or(0, |frame| frame.pixels().as_ptr() as usize as u32)
    }

    pub fn screenshot_len(&self) -> u32 {
        self.screenshot_buf
            .as_ref()
            .map_or(0, |frame| frame.pixels().len() as u32)
    }
}

impl RetromCmvsEngine {
    fn tick_slice(
        &mut self,
        delta_ms: u32,
        keys: &[u8],
        [x, y]: [i32; 2],
        focused: bool,
        budget: &mut FrameBudget,
    ) -> Result<u8, JsValue> {
        let session = &mut self.session;
        let backend = &mut self.backend;
        let scale_filter = self.scale_filter;
        let output = self.output;
        let frame_seq = &mut self.frame_seq;
        let cpu_present = &mut self.cpu_present;
        (|| -> Result<u8, Box<dyn Error + Send + Sync>> {
            session.runtime.set_focused(focused);
            session.runtime.poll_audio_output()?;
            if !focused {
                session.input.clear(session.runtime.input_mut());
            }
            let bindings = &session.bindings;
            let input_state = &mut session.input;
            session
                .driver
                .sample_input(session.runtime.input_mut(), |input| {
                    input_state.set_held_codes(keys);
                    input_state.set_pointer(x, y);
                    input_state.sample(bindings, input);
                });
            #[cfg(target_arch = "wasm32")]
            let display = backend.preferences();
            let outcome = session
                .driver
                .run_slice(&mut session.runtime, budget, |runtime| runtime.tick(backend))?;
            #[cfg(target_arch = "wasm32")]
            if (outcome == FrameOutcome::Inactive || display != backend.preferences())
                && let Some(gpu) = &mut backend.gpu
            {
                gpu.invalidate();
            }
            match outcome {
                FrameOutcome::Yield => {
                    session
                        .driver
                        .finish_frame(&mut session.runtime, delta_ms.min(250))?;
                    #[cfg(target_arch = "wasm32")]
                    {
                        let display = backend.preferences();
                        if let Some(gpu) = &mut backend.gpu {
                            if gpu.draw(
                                &session.runtime,
                                &mut session.font,
                                display,
                                output,
                                scale_filter,
                            )? {
                                backend.frame = None;
                                *frame_seq = frame_seq.wrapping_add(1);
                            }
                            return Ok(1);
                        }
                    }
                    let frame =
                        session.compose_cpu_frame(backend.preferences().render_mode == 1, true)?;
                    if let Some(filter) = scale_filter {
                        *cpu_present = Some(frame.presentation_canvas(output, 3, filter)?);
                    } else {
                        *cpu_present = None;
                    }
                    backend.frame = Some(frame);
                    *frame_seq = frame_seq.wrapping_add(1);
                    Ok(1)
                }
                FrameOutcome::Stopped(RuntimeEvent::DeviceFramePending) => Ok(4),
                FrameOutcome::Stopped(RuntimeEvent::Quit) => Ok(2),
                FrameOutcome::Inactive => Ok(3),
                FrameOutcome::Stopped(event) => {
                    Err(format!("browser runtime stopped: {event:?}").into())
                }
                FrameOutcome::BudgetExhausted => Ok(0),
            }
        })()
        .map_err(js_error)
    }

    #[allow(clippy::too_many_arguments)]
    fn create(
        font: Vec<u8>,
        profile: &str,
        text_encoding: &str,
        sample_rate: u32,
        scale_filter: Option<&str>,
        anti_aliasing: Option<&str>,
        render_scale: Option<&str>,
        text_hook: Option<&[u8]>,
    ) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let parsed_hook = parse_retrom_text_hook(text_hook)?;
        let root = Path::new("/game");
        let fs: Arc<dyn HostFs> = Arc::new(WebFs);
        let encoding_policy = parse_encoding_policy(text_encoding)?;
        let bootstrap = profile_detect::resolve_bootstrap(
            Arc::clone(&fs),
            root,
            Some(profile),
            encoding_policy,
        )?;
        let profile_id = bootstrap.game.selection.profile.id.clone();
        let font = FontRenderer::from_bytes(font, 0)?.with_text_encoding(bootstrap.encoding);
        if let Some(hook) = parsed_hook.as_ref() {
            font.set_font_priority(hook.font_priority())?;
        }
        let text_hook_provider: Option<Arc<dyn cmvs_core::TextHookProvider>> =
            parsed_hook.map(|hook| hook as Arc<dyn cmvs_core::TextHookProvider>);
        let mut session = bootstrap.into_session(
            font,
            SessionConfig {
                saves: SaveStorage::UserDirectory("/user".into()),
                skip_auto_resume: false,
                movie: MovieConfig::Synchronous,
                raw_image_cache: Some(RAW_IMAGE_CACHE_BYTES),
                decoded_image_cache: None,
                key_bindings: KeyBindingPolicy::Optional,
                text_hook: text_hook_provider,
                ..SessionConfig::single_threaded()
            },
        )?;
        let rate = sample_rate.clamp(8_000, 192_000);
        let (audio, pcm_output) =
            NativeAudio::pull_with_fs_and_clock(root, fs, rate, 2, Arc::new(fs::now_ms))?;
        let audio_control = audio.host_control();
        session.runtime.set_audio_backend(Box::new(audio))?;
        let backend = RetromBackend::with_preferences(
            session.runtime.screen_size(),
            session.runtime.display_preferences(),
            session.runtime.machine().text_encoding(),
        )?;
        let scale_filter = session.runtime.scale_filter_override(scale_filter)?;
        let anti_aliasing = session.runtime.anti_aliasing_override(anti_aliasing)?;
        let render_scale = session.runtime.render_scale_override(render_scale)?;
        #[cfg(not(target_arch = "wasm32"))]
        let _ = (anti_aliasing, render_scale);
        let output = backend.size;
        Ok(Self {
            session,
            backend,
            audio_control,
            pcm_output,
            profile_id,
            scale_filter,
            #[cfg(target_arch = "wasm32")]
            anti_aliasing,
            #[cfg(target_arch = "wasm32")]
            render_scale,
            output,
            paused: false,
            frame_seq: 0,
            cpu_present: None,
            screenshot_buf: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_encoding_options_and_rejects_unknown() {
        assert_eq!(
            parse_encoding_policy("auto").unwrap(),
            EncodingPolicy::AutoDefaultShiftJis
        );
        assert_eq!(
            parse_encoding_policy("shift-jis").unwrap(),
            EncodingPolicy::Explicit(TextEncoding::ShiftJis)
        );
        assert_eq!(
            parse_encoding_policy("gbk").unwrap(),
            EncodingPolicy::Explicit(TextEncoding::Gbk)
        );
        assert_eq!(
            parse_encoding_policy("utf-8").unwrap(),
            EncodingPolicy::Explicit(TextEncoding::Utf8)
        );
        assert!(parse_encoding_policy("invalid-encoding").is_err());
    }

    #[test]
    fn exposes_all_builtin_profiles_including_cmvs_and_cvns() {
        let profiles = builtin_profiles();
        assert!(profiles.iter().any(|p| p == "cmvs-20160201"));
        assert!(profiles.iter().any(|p| p == "cmvs-20221105"));
        assert!(profiles.iter().any(|p| p == "cvns-20090203"));
        assert_eq!(profiles.len(), 24);
    }

    #[test]
    fn validates_retrom_text_hook_payloads() {
        assert!(parse_retrom_text_hook(None).unwrap().is_none());
        assert!(parse_retrom_text_hook(Some(&[])).unwrap().is_none());

        let valid = cmvs_font::text_hook::TextHook::encode(
            true,
            &[("アリス", "爱丽丝")],
            &[],
            &[("おはよう", "早上好")],
        );
        let parsed = parse_retrom_text_hook(Some(&valid))
            .unwrap()
            .expect("parsed text hook");
        assert!(parsed.font_priority());
        assert!(parsed.is_active());

        let err = parse_retrom_text_hook(Some(b"BAD_MAGIC")).unwrap_err();
        assert!(
            err.to_string().starts_with("CMVS_TEXT_HOOK_INVALID:"),
            "unexpected error: {err}"
        );
    }
}
