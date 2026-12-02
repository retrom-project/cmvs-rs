//! Worker-owned WebGPU / WebGL2 (`wgpu::Backends::GL`) surface on OffscreenCanvas.
use cmvs_core::{
    host::settings::DisplayPreferences,
    render::{
        raster::{RenderScale, ScaleFilter},
        viewport::Viewport,
    },
    runtime::Runtime,
};
use cmvs_font::font::FontRenderer;
use cmvs_host::{GpuTarget, with_gpu_target};
use cmvs_wgpu::{GpuFrame, Presenter, Renderer, wgpu};
use std::error::Error;
use web_sys::OffscreenCanvas;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuBackendKind {
    WebGpu,
    WebGl2,
}

impl GpuBackendKind {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "webgpu" => Some(Self::WebGpu),
            "webgl2" | "webgl" => Some(Self::WebGl2),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::WebGpu => "webgpu",
            Self::WebGl2 => "webgl2",
        }
    }

    fn backends(self) -> wgpu::Backends {
        match self {
            Self::WebGpu => wgpu::Backends::BROWSER_WEBGPU,
            Self::WebGl2 => wgpu::Backends::GL,
        }
    }
}

pub struct BrowserGpu {
    kind: GpuBackendKind,
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    canvas: OffscreenCanvas,
    renderer: Renderer,
    presenter: Presenter,
    pub frame: Option<GpuFrame>,
    pub capture: Option<GpuFrame>,
}

impl BrowserGpu {
    pub async fn new(
        canvas: OffscreenCanvas,
        kind: GpuBackendKind,
        size: [u32; 2],
        anti_aliasing: bool,
        render_scale: RenderScale,
    ) -> Result<Self, Box<dyn Error + Send + Sync>> {
        canvas.set_width(size[0]);
        canvas.set_height(size[1]);
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: kind.backends(),
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let surface =
            instance.create_surface(wgpu::SurfaceTarget::OffscreenCanvas(canvas.clone()))?;
        let (mut renderer, adapter) = Renderer::new_async(&instance, Some(&surface)).await?;
        renderer.set_anti_aliasing(anti_aliasing);
        renderer.set_render_scale(render_scale);
        let presenter = Presenter::new(surface, &adapter, &renderer)?;
        Ok(Self {
            kind,
            instance,
            adapter,
            canvas,
            renderer,
            presenter,
            frame: None,
            capture: None,
        })
    }

    pub fn backend_name(&self) -> &'static str {
        self.kind.name()
    }

    pub fn invalidate(&mut self) {
        self.presenter.invalidate();
    }

    pub fn texture_limit(&self) -> u32 {
        self.renderer.device.limits().max_texture_dimension_2d
    }

    pub fn draw(
        &mut self,
        startup: &Runtime,
        font: &mut FontRenderer,
        display: DisplayPreferences,
        output: [u32; 2],
        filter: Option<ScaleFilter>,
    ) -> Result<bool, Box<dyn Error + Send + Sync>> {
        self.renderer.check()?;
        if self.presenter.lost {
            let surface = self
                .instance
                .create_surface(wgpu::SurfaceTarget::OffscreenCanvas(self.canvas.clone()))?;
            self.presenter = Presenter::new(surface, &self.adapter, &self.renderer)?;
        }
        let linear = display.render_mode == 1;
        let mode = if filter.is_some() || self.renderer.render_scale() != RenderScale::Original {
            3
        } else {
            cmvs_core::render::viewport::presentation_mode(
                display.fullscreen,
                display.aspect_scaling,
                display.aspect_mode,
            )
        };
        let logical = startup.screen_size();
        let viewport = Viewport::new(logical, output, mode)
            .ok()
            .map(|view| [view.width, view.height]);
        self.renderer.set_viewport_size(viewport);
        let render_size = self.renderer.resolved_render_size(logical);
        font.set_raster_scale(RenderScale::font_scale(logical, render_size));
        let frame = with_gpu_target(startup, Some(font), linear, |target| match target {
            GpuTarget::Movie {
                image,
                size,
                render_mode,
            } => self.renderer.render_image(image, size, render_mode),
            GpuTarget::Scene(scene) => self.renderer.render(&scene),
        })?;
        if self.canvas.width() != output[0] {
            self.presenter.invalidate();
            self.canvas.set_width(output[0]);
        }
        if self.canvas.height() != output[1] {
            self.presenter.invalidate();
            self.canvas.set_height(output[1]);
        }
        let filter = filter.unwrap_or_else(|| linear.into());
        if startup.capture_due() {
            self.presenter.invalidate();
        }
        let presented = self.presenter.present_if_changed(
            &self.renderer,
            &frame,
            output,
            mode,
            filter,
            false,
        )?;
        if presented {
            self.capture = None;
            self.frame = Some(frame);
        } else if startup.capture_due() {
            self.capture = Some(frame);
        }
        Ok(presented)
    }
}
