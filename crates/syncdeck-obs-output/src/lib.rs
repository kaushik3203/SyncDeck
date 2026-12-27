//! Borderless PC cast window and optional virtual source output (Cast Source Only; no recording or muxing).

use bytemuck::{Pod, Zeroable};
use std::borrow::Cow;
use std::sync::{Arc, Mutex};
use syncdeck_decode::{DecodedFrame, PixelFormat};
use wgpu::util::DeviceExt;
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::{ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Fullscreen, Window, WindowAttributes, WindowId};

/// Touch action phases emitted by the desktop cast window to the receiver control router.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastTouchPhase {
    Down,
    Move,
    Up,
}

/// Interactive input event captured from the desktop cast window (`SyncDeck Cast Output`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CastInputEvent {
    Touch {
        pointer_id: u8,
        x_norm: f32,
        y_norm: f32,
        phase: CastTouchPhase,
    },
    AndroidKey {
        keycode: u32,
        pressed: bool,
    },
}

/// Channel sender used to forward PC window touch/key inputs to an active Android session.
pub type CastInputSender = std::sync::mpsc::Sender<CastInputEvent>;

/// Default window title used by OBS Window Capture / Game Capture.
pub const CAST_WINDOW_TITLE: &str = "SyncDeck Cast Output";

/// Optional virtual camera / virtual video source hook (no file recording or RTMP/SRT/HLS).
pub trait VirtualCastSink: Send {
    fn sink_name(&self) -> &'static str;
    fn push_rgba_frame(&mut self, width: u32, height: u32, rgba: &[u8]);
}

/// Default no-op virtual source when only the borderless PC cast window is active.
#[derive(Debug, Default)]
pub struct NoOpVirtualSink;

impl VirtualCastSink for NoOpVirtualSink {
    fn sink_name(&self) -> &'static str {
        "none"
    }

    fn push_rgba_frame(&mut self, _width: u32, _height: u32, _rgba: &[u8]) {}
}

/// Aspect-ratio-preserving NDC scale `[scale_x, scale_y]` for rendering portrait or landscape frames.
pub fn compute_aspect_scale(win_w: u32, win_h: u32, src_w: u32, src_h: u32) -> [f32; 2] {
    if win_w == 0 || win_h == 0 || src_w == 0 || src_h == 0 {
        return [1.0, 1.0];
    }
    let win_aspect = win_w as f32 / win_h as f32;
    let src_aspect = src_w as f32 / src_h as f32;
    if src_aspect > win_aspect {
        [1.0, win_aspect / src_aspect]
    } else {
        [src_aspect / win_aspect, 1.0]
    }
}

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct CastUniforms {
    scale: [f32; 2],
    is_nv12: u32,
    _pad: u32,
}

const CAST_SHADER_WGSL: &str = r#"
struct Uniforms {
    scale: vec2<f32>,
    is_nv12: u32,
    _pad: u32,
};

@group(0) @binding(0) var rgba_tex: texture_2d<f32>;
@group(0) @binding(1) var y_tex: texture_2d<f32>;
@group(0) @binding(2) var uv_tex: texture_2d<f32>;
@group(0) @binding(3) var frame_sampler: sampler;
@group(0) @binding(4) var<uniform> uniforms: Uniforms;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    var positions = array<vec2<f32>, 4>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 1.0, -1.0),
        vec2<f32>(-1.0,  1.0),
        vec2<f32>( 1.0,  1.0),
    );
    var uvs = array<vec2<f32>, 4>(
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
    );
    var out: VsOut;
    let p = positions[idx];
    out.pos = vec4<f32>(p.x * uniforms.scale.x, p.y * uniforms.scale.y, 0.0, 1.0);
    out.uv = uvs[idx];
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    if (uniforms.is_nv12 == 0u) {
        return textureSample(rgba_tex, frame_sampler, in.uv);
    }
    let y = textureSample(y_tex, frame_sampler, in.uv).r;
    let uv = textureSample(uv_tex, frame_sampler, in.uv).rg - vec2<f32>(0.5, 0.5);
    // BT.709 video range conversion on GPU (zero CPU overhead).
    let y_adj = max(0.0, (y - 0.0625) * 1.16438);
    let r = clamp(y_adj + 1.79274 * uv.y, 0.0, 1.0);
    let g = clamp(y_adj - 0.21325 * uv.x - 0.53291 * uv.y, 0.0, 1.0);
    let b = clamp(y_adj + 2.11240 * uv.x, 0.0, 1.0);
    return vec4<f32>(r, g, b, 1.0);
}
"#;

struct GpuRenderer {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    uniform_buffer: wgpu::Buffer,
    rgba_texture: wgpu::Texture,
    y_texture: wgpu::Texture,
    uv_texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    src_width: u32,
    src_height: u32,
    is_nv12: bool,
}

impl GpuRenderer {
    fn new(window: Arc<Window>) -> Result<Self, String> {
        let size = window.inner_size();
        let width = size.width.max(1);
        let height = size.height.max(1);

        let instance = wgpu::Instance::default();
        let surface = instance
            .create_surface(window.clone())
            .map_err(|e| format!("wgpu create_surface: {e}"))?;

        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
        .ok_or_else(|| "no compatible GPU adapter found".to_string())?;

        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("SyncDeck GPU Device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::default(),
                memory_hints: wgpu::MemoryHints::Performance,
            },
            None,
        ))
        .map_err(|e| format!("request_device: {e}"))?;

        let caps = surface.get_capabilities(&adapter);
        // Prefer linear UNORM swapchain so BT.709 YUV->RGB maps without double-gamma washout.
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !f.is_srgb())
            .unwrap_or(caps.formats[0]);

        let present_mode = if caps.present_modes.contains(&wgpu::PresentMode::Mailbox) {
            wgpu::PresentMode::Mailbox
        } else {
            wgpu::PresentMode::Fifo
        };

        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width,
            height,
            present_mode,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 1,
        };
        surface.configure(&device, &config);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("SyncDeck Cast Shader"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(CAST_SHADER_WGSL)),
        });

        let tex_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                multisampled: false,
                view_dimension: wgpu::TextureViewDimension::D2,
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
            },
            count: None,
        };

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Cast BindGroupLayout"),
            entries: &[
                tex_entry(0),
                tex_entry(1),
                tex_entry(2),
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Cast PipelineLayout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Cast RenderPipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let uniform_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Cast Scale Uniform"),
            contents: bytemuck::bytes_of(&CastUniforms {
                scale: [1.0, 1.0],
                is_nv12: 0,
                _pad: 0,
            }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        let (src_width, src_height) = (16, 16);
        let rgba_texture = Self::create_tex(
            &device,
            "RgbaTex",
            src_width,
            src_height,
            wgpu::TextureFormat::Rgba8Unorm,
        );
        let y_texture = Self::create_tex(
            &device,
            "YTex",
            src_width,
            src_height,
            wgpu::TextureFormat::R8Unorm,
        );
        let uv_texture = Self::create_tex(
            &device,
            "UvTex",
            src_width / 2,
            src_height / 2,
            wgpu::TextureFormat::Rg8Unorm,
        );

        let init_rgba = vec![16u8; (src_width * src_height * 4) as usize];
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &rgba_texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &init_rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(src_width * 4),
                rows_per_image: Some(src_height),
            },
            wgpu::Extent3d {
                width: src_width,
                height: src_height,
                depth_or_array_layers: 1,
            },
        );

        let bind_group = Self::create_bind_group(
            &device,
            &bind_group_layout,
            &rgba_texture,
            &y_texture,
            &uv_texture,
            &sampler,
            &uniform_buffer,
        );

        Ok(Self {
            window,
            surface,
            device,
            queue,
            config,
            pipeline,
            bind_group_layout,
            sampler,
            uniform_buffer,
            rgba_texture,
            y_texture,
            uv_texture,
            bind_group,
            src_width,
            src_height,
            is_nv12: false,
        })
    }

    fn create_tex(
        device: &wgpu::Device,
        label: &str,
        width: u32,
        height: u32,
        format: wgpu::TextureFormat,
    ) -> wgpu::Texture {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: width.max(1),
                height: height.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        })
    }

    fn create_bind_group(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        rgba_tex: &wgpu::Texture,
        y_tex: &wgpu::Texture,
        uv_tex: &wgpu::Texture,
        sampler: &wgpu::Sampler,
        uniform_buffer: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        let rgba_view = rgba_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let y_view = y_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let uv_view = uv_tex.create_view(&wgpu::TextureViewDescriptor::default());
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Cast BindGroup"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&rgba_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&y_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&uv_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: uniform_buffer.as_entire_binding(),
                },
            ],
        })
    }

    fn resize(&mut self, new_size: PhysicalSize<u32>) {
        if new_size.width > 0 && new_size.height > 0 {
            self.config.width = new_size.width;
            self.config.height = new_size.height;
            self.surface.configure(&self.device, &self.config);
            self.update_uniforms();
        }
    }

    fn upload_frame(&mut self, frame: &DecodedFrame) {
        if frame.width == 0 || frame.height == 0 {
            return;
        }
        let next_is_nv12 = frame.format == PixelFormat::Nv12;

        if frame.width != self.src_width || frame.height != self.src_height {
            self.src_width = frame.width;
            self.src_height = frame.height;
            self.rgba_texture = Self::create_tex(
                &self.device,
                "RgbaTex",
                frame.width,
                frame.height,
                wgpu::TextureFormat::Rgba8Unorm,
            );
            self.y_texture = Self::create_tex(
                &self.device,
                "YTex",
                frame.width,
                frame.height,
                wgpu::TextureFormat::R8Unorm,
            );
            self.uv_texture = Self::create_tex(
                &self.device,
                "UvTex",
                (frame.width / 2).max(1),
                (frame.height / 2).max(1),
                wgpu::TextureFormat::Rg8Unorm,
            );
            self.bind_group = Self::create_bind_group(
                &self.device,
                &self.bind_group_layout,
                &self.rgba_texture,
                &self.y_texture,
                &self.uv_texture,
                &self.sampler,
                &self.uniform_buffer,
            );
            self.is_nv12 = next_is_nv12;
            self.update_uniforms();
        } else if self.is_nv12 != next_is_nv12 {
            self.is_nv12 = next_is_nv12;
            self.update_uniforms();
        }

        match frame.format {
            PixelFormat::Nv12 => {
                let w = frame.width as usize;
                let h = frame.height as usize;
                let y_len = w * h;
                let uv_w = (frame.width / 2).max(1);
                let uv_h = (frame.height / 2).max(1);
                let uv_len = (uv_w as usize) * (uv_h as usize) * 2;
                if frame.data.len() < y_len + uv_len {
                    return;
                }
                self.queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &self.y_texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &frame.data[..y_len],
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(frame.width),
                        rows_per_image: Some(frame.height),
                    },
                    wgpu::Extent3d {
                        width: frame.width,
                        height: frame.height,
                        depth_or_array_layers: 1,
                    },
                );
                self.queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &self.uv_texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &frame.data[y_len..y_len + uv_len],
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(uv_w * 2),
                        rows_per_image: Some(uv_h),
                    },
                    wgpu::Extent3d {
                        width: uv_w,
                        height: uv_h,
                        depth_or_array_layers: 1,
                    },
                );
            }
            PixelFormat::Rgba8 => {
                let expected = (frame.width * frame.height * 4) as usize;
                if frame.data.len() < expected {
                    return;
                }
                self.queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &self.rgba_texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &frame.data[..expected],
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(frame.width * 4),
                        rows_per_image: Some(frame.height),
                    },
                    wgpu::Extent3d {
                        width: frame.width,
                        height: frame.height,
                        depth_or_array_layers: 1,
                    },
                );
            }
        }
    }

    fn update_uniforms(&self) {
        let scale = compute_aspect_scale(
            self.config.width,
            self.config.height,
            self.src_width,
            self.src_height,
        );
        self.queue.write_buffer(
            &self.uniform_buffer,
            0,
            bytemuck::bytes_of(&CastUniforms {
                scale,
                is_nv12: u32::from(self.is_nv12),
                _pad: 0,
            }),
        );
    }

    fn render(&mut self) -> Result<(), wgpu::SurfaceError> {
        let output = self.surface.get_current_texture()?;
        let view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("Cast Render Encoder"),
            });

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Cast RenderPass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                occlusion_query_set: None,
                timestamp_writes: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind_group, &[]);
            pass.draw(0..4, 0..1);
        }

        self.queue.submit(std::iter::once(encoder.finish()));
        output.present();
        Ok(())
    }
}

/// Thread-safe 1-slot mailbox holding only the newest decoded frame.
#[derive(Clone, Default)]
pub struct FrameMailbox {
    latest: Arc<Mutex<Option<DecodedFrame>>>,
}

impl FrameMailbox {
    /// Creates an empty 1-slot frame mailbox.
    pub fn new() -> Self {
        Self::default()
    }

    /// Stores the newest decoded frame, overwriting any unrendered older frame.
    pub fn publish(&self, frame: DecodedFrame) {
        if let Ok(mut guard) = self.latest.lock() {
            *guard = Some(frame);
        }
    }

    /// Takes the newest unrendered frame if present.
    pub fn take(&self) -> Option<DecodedFrame> {
        self.latest.lock().ok().and_then(|mut g| g.take())
    }
}

/// Event-driven handle used by decoder threads to wake the render window immediately on new frames.
#[derive(Clone)]
pub struct FrameNotifier {
    mailbox: FrameMailbox,
    proxy: EventLoopProxy<()>,
}

impl FrameNotifier {
    /// Publishes a decoded frame into the 1-slot mailbox and wakes the winit event loop.
    pub fn push(&self, frame: DecodedFrame) {
        self.mailbox.publish(frame);
        let _ = self.proxy.send_event(());
    }
}

struct CastWindowApp {
    base_title: String,
    mailbox: FrameMailbox,
    input_tx: Option<CastInputSender>,
    renderer: Option<GpuRenderer>,
    decorated: bool,
    control_enabled: bool,
    alt_held: bool,
    cursor_pos: Option<(f64, f64)>,
    left_touch_active: bool,
    last_touch_norm: (f32, f32),
    last_move_sent: std::time::Instant,
}

impl CastWindowApp {
    fn window_title(&self) -> String {
        let mode = if self.control_enabled {
            "Control: ON | C=DragMode | Alt+Drag=Move | F11=Full"
        } else {
            "DragMode | C=Control ON | F11=Full"
        };
        format!("{} [{}]", self.base_title, mode)
    }

    fn refresh_title(&self) {
        if let Some(r) = &self.renderer {
            r.window.set_title(&self.window_title());
        }
    }

    fn toggle_fullscreen(&self) {
        if let Some(r) = &self.renderer {
            let next = if r.window.fullscreen().is_some() {
                None
            } else {
                Some(Fullscreen::Borderless(None))
            };
            r.window.set_fullscreen(next);
        }
    }

    fn toggle_borderless(&mut self) {
        if let Some(r) = &self.renderer {
            self.decorated = !self.decorated;
            r.window.set_decorations(self.decorated);
        }
    }

    fn map_cursor_to_video(&self, x: f64, y: f64) -> Option<(f32, f32)> {
        let r = self.renderer.as_ref()?;
        let size = r.window.inner_size();
        if size.width == 0 || size.height == 0 {
            return None;
        }
        let scale = compute_aspect_scale(size.width, size.height, r.src_width, r.src_height);
        let ndc_x = (x as f32 / size.width as f32) * 2.0 - 1.0;
        let ndc_y = 1.0 - (y as f32 / size.height as f32) * 2.0;
        let x_norm = ((ndc_x / scale[0]) + 1.0) * 0.5;
        let y_norm = (1.0 - (ndc_y / scale[1])) * 0.5;
        Some((x_norm, y_norm))
    }

    fn emit_input(&self, evt: CastInputEvent) {
        if let Some(tx) = &self.input_tx {
            let _ = tx.send(evt);
        }
    }
}

impl ApplicationHandler<()> for CastWindowApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.renderer.is_some() {
            return;
        }
        let attrs = WindowAttributes::default()
            .with_title(self.window_title())
            .with_decorations(self.decorated)
            .with_resizable(true)
            .with_inner_size(PhysicalSize::new(1280, 720));

        match event_loop.create_window(attrs) {
            Ok(win) => match GpuRenderer::new(Arc::new(win)) {
                Ok(r) => {
                    r.window.request_redraw();
                    self.renderer = Some(r);
                }
                Err(err) => {
                    eprintln!("[obs-output] GPU renderer init failed: {err}");
                    event_loop.exit();
                }
            },
            Err(err) => {
                eprintln!("[obs-output] create_window failed: {err}");
                event_loop.exit();
            }
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, _event: ()) {
        if let Some(r) = &self.renderer {
            r.window.request_redraw();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::ModifiersChanged(mods) => {
                self.alt_held = mods.state().alt_key();
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor_pos = Some((position.x, position.y));
                if self.left_touch_active && self.control_enabled {
                    let now = std::time::Instant::now();
                    if now.duration_since(self.last_move_sent)
                        >= std::time::Duration::from_millis(12)
                    {
                        if let Some((nx, ny)) = self.map_cursor_to_video(position.x, position.y) {
                            let clamped = (nx.clamp(0.0, 1.0), ny.clamp(0.0, 1.0));
                            self.last_touch_norm = clamped;
                            self.last_move_sent = now;
                            self.emit_input(CastInputEvent::Touch {
                                pointer_id: 2,
                                x_norm: clamped.0,
                                y_norm: clamped.1,
                                phase: CastTouchPhase::Move,
                            });
                        }
                    }
                }
            }
            WindowEvent::MouseInput {
                button: MouseButton::Left,
                state: ElementState::Pressed,
                ..
            } => {
                if !self.control_enabled || self.alt_held {
                    if let Some(r) = &self.renderer {
                        if r.window.fullscreen().is_none() {
                            let _ = r.window.drag_window();
                        }
                    }
                    return;
                }
                if let Some((cx, cy)) = self.cursor_pos {
                    if let Some((nx, ny)) = self.map_cursor_to_video(cx, cy) {
                        if (0.0..=1.0).contains(&nx) && (0.0..=1.0).contains(&ny) {
                            self.left_touch_active = true;
                            self.last_touch_norm = (nx, ny);
                            self.last_move_sent = std::time::Instant::now();
                            self.emit_input(CastInputEvent::Touch {
                                pointer_id: 2,
                                x_norm: nx,
                                y_norm: ny,
                                phase: CastTouchPhase::Down,
                            });
                            return;
                        }
                    }
                }
                if let Some(r) = &self.renderer {
                    if r.window.fullscreen().is_none() {
                        let _ = r.window.drag_window();
                    }
                }
            }
            WindowEvent::MouseInput {
                button: MouseButton::Left,
                state: ElementState::Released,
                ..
            } => {
                if self.left_touch_active {
                    self.left_touch_active = false;
                    let (nx, ny) = self
                        .cursor_pos
                        .and_then(|(cx, cy)| self.map_cursor_to_video(cx, cy))
                        .map(|(x, y)| (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)))
                        .unwrap_or(self.last_touch_norm);
                    self.emit_input(CastInputEvent::Touch {
                        pointer_id: 2,
                        x_norm: nx,
                        y_norm: ny,
                        phase: CastTouchPhase::Up,
                    });
                }
            }
            WindowEvent::MouseInput {
                button: MouseButton::Right,
                state,
                ..
            } => {
                if self.control_enabled {
                    self.emit_input(CastInputEvent::AndroidKey {
                        keycode: 4, // Android KEYCODE_BACK
                        pressed: state == ElementState::Pressed,
                    });
                }
            }
            WindowEvent::MouseInput {
                button: MouseButton::Middle,
                state,
                ..
            } => {
                if self.control_enabled {
                    self.emit_input(CastInputEvent::AndroidKey {
                        keycode: 3, // Android KEYCODE_HOME
                        pressed: state == ElementState::Pressed,
                    });
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if self.control_enabled && !self.left_touch_active {
                    let dy = match delta {
                        MouseScrollDelta::LineDelta(_, y) => y * 0.14,
                        MouseScrollDelta::PixelDelta(pos) => {
                            (pos.y as f32 / 600.0).clamp(-0.25, 0.25)
                        }
                    };
                    if dy.abs() > 0.01 {
                        let (cx, cy) = self
                            .cursor_pos
                            .and_then(|(x, y)| self.map_cursor_to_video(x, y))
                            .map(|(x, y)| (x.clamp(0.1, 0.9), y.clamp(0.2, 0.8)))
                            .unwrap_or((0.5, 0.5));
                        let end_y = (cy + dy).clamp(0.05, 0.95);
                        self.emit_input(CastInputEvent::Touch {
                            pointer_id: 3,
                            x_norm: cx,
                            y_norm: cy,
                            phase: CastTouchPhase::Down,
                        });
                        self.emit_input(CastInputEvent::Touch {
                            pointer_id: 3,
                            x_norm: cx,
                            y_norm: end_y,
                            phase: CastTouchPhase::Move,
                        });
                        self.emit_input(CastInputEvent::Touch {
                            pointer_id: 3,
                            x_norm: cx,
                            y_norm: end_y,
                            phase: CastTouchPhase::Up,
                        });
                    }
                }
            }
            WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        physical_key: PhysicalKey::Code(code),
                        state: ElementState::Pressed,
                        ..
                    },
                ..
            } => match code {
                KeyCode::Escape => {
                    if let Some(r) = &self.renderer {
                        if r.window.fullscreen().is_some() {
                            r.window.set_fullscreen(None);
                            return;
                        }
                    }
                    event_loop.exit();
                }
                KeyCode::F11 => self.toggle_fullscreen(),
                KeyCode::KeyB => self.toggle_borderless(),
                KeyCode::KeyC => {
                    self.control_enabled = !self.control_enabled;
                    self.left_touch_active = false;
                    self.refresh_title();
                }
                KeyCode::Home if self.control_enabled => {
                    self.emit_input(CastInputEvent::AndroidKey {
                        keycode: 3,
                        pressed: true,
                    });
                }
                _ => {}
            },
            WindowEvent::Resized(new_size) => {
                if let Some(r) = &mut self.renderer {
                    r.resize(new_size);
                    r.window.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => {
                if let Some(r) = &mut self.renderer {
                    if let Some(frame) = self.mailbox.take() {
                        r.upload_frame(&frame);
                    }
                    match r.render() {
                        Ok(()) => {}
                        Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                            r.resize(r.window.inner_size());
                        }
                        Err(wgpu::SurfaceError::OutOfMemory) => event_loop.exit(),
                        Err(_) => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        event_loop.set_control_flow(ControlFlow::Wait);
    }
}

/// Opens the OBS-capturable PC cast window on the main thread with live touch/key forwarding.
pub fn run_borderless_cast_window<F>(
    device_label: Option<&str>,
    input_tx: Option<CastInputSender>,
    on_ready: F,
) -> Result<(), String>
where
    F: FnOnce(FrameNotifier),
{
    let event_loop = EventLoop::<()>::with_user_event()
        .build()
        .map_err(|e| format!("EventLoop::build: {e}"))?;
    event_loop.set_control_flow(ControlFlow::Wait);

    let mailbox = FrameMailbox::new();
    let notifier = FrameNotifier {
        mailbox: mailbox.clone(),
        proxy: event_loop.create_proxy(),
    };
    on_ready(notifier);

    let base_title = match device_label {
        Some(name) if !name.trim().is_empty() => format!("{CAST_WINDOW_TITLE} — {name}"),
        _ => CAST_WINDOW_TITLE.to_string(),
    };

    let mut app = CastWindowApp {
        base_title,
        mailbox,
        input_tx,
        renderer: None,
        decorated: true,
        control_enabled: true,
        alt_held: false,
        cursor_pos: None,
        left_touch_active: false,
        last_touch_norm: (0.5, 0.5),
        last_move_sent: std::time::Instant::now(),
    };
    event_loop
        .run_app(&mut app)
        .map_err(|e| format!("EventLoop::run_app: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_portrait_and_landscape_aspect_ratios() {
        // 9:16 portrait source inside 16:9 window -> scale_x < 1.0, scale_y == 1.0
        let portrait = compute_aspect_scale(1920, 1080, 1080, 1920);
        assert!(portrait[0] < 0.4 && (portrait[1] - 1.0).abs() < 1e-5);

        // 16:9 landscape source inside 16:9 window -> [1.0, 1.0]
        let landscape = compute_aspect_scale(1280, 720, 1920, 1080);
        assert!((landscape[0] - 1.0).abs() < 1e-5 && (landscape[1] - 1.0).abs() < 1e-5);
    }
}
