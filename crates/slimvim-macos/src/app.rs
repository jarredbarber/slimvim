use std::sync::Arc;
use std::time::{Duration, Instant};

use slimvim_core::EditIntent;
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow};
use winit::keyboard::ModifiersState;
use winit::window::{Window, WindowId};

use crate::input::{ime_to_intent, mouse_to_intent, mouse_wheel_to_lines, winit_key_to_chord};
use crate::renderer::WgpuRenderer;
use crate::session::EditorSession;

struct GpuWindowState {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    surface_config: wgpu::SurfaceConfiguration,
    renderer: WgpuRenderer,
}

/// `winit` `ApplicationHandler` driving a `wgpu` Metal window and `EditorSession`.
pub struct NativeApp {
    session: EditorSession,
    gpu: Option<GpuWindowState>,
    modifiers: ModifiersState,
    cursor_pos: Option<PhysicalPosition<f64>>,
    start_instant: Instant,
}

impl NativeApp {
    #[must_use]
    pub fn new(session: EditorSession) -> Self {
        Self {
            session,
            gpu: None,
            modifiers: ModifiersState::empty(),
            cursor_pos: None,
            start_instant: Instant::now(),
        }
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.start_instant.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn sync_window_metadata(&mut self) {
        let Some(gpu) = &mut self.gpu else {
            return;
        };
        gpu.renderer
            .set_floating_opacity(self.session.floating_opacity());
        gpu.renderer
            .set_backdrop_blur(self.session.backdrop_blur());
        gpu.renderer.set_scale_factor(self.session.dpr());
        gpu.window.set_title(&self.session.window_title());
        let (x, y, w, h) = self.session.ime_cursor_pixel_rect();
        gpu.window.set_ime_cursor_area(
            PhysicalPosition::new(x, y),
            PhysicalSize::new(w.max(1.0), h.max(1.0)),
        );
    }

    fn request_redraw(&self) {
        if let Some(gpu) = &self.gpu {
            gpu.window.request_redraw();
        }
    }
}

impl ApplicationHandler for NativeApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gpu.is_some() {
            return;
        }

        let attrs = Window::default_attributes()
            .with_title(self.session.window_title())
            .with_inner_size(winit::dpi::LogicalSize::new(1100.0, 760.0));

        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(err) => {
                tracing::error!("failed to create window: {err}");
                event_loop.exit();
                return;
            }
        };

        window.set_ime_allowed(true);

        let size = window.inner_size();
        let scale = window.scale_factor();
        let instance = WgpuRenderer::create_instance();
        let surface = match instance.create_surface(Arc::clone(&window)) {
            Ok(s) => s,
            Err(err) => {
                tracing::error!("failed to create wgpu surface: {err}");
                event_loop.exit();
                return;
            }
        };

        let (renderer, surface_config) = match WgpuRenderer::new_for_surface(
            &instance,
            &surface,
            size.width.max(1),
            size.height.max(1),
        ) {
            Ok(pair) => pair,
            Err(err) => {
                tracing::error!("failed to initialize wgpu renderer: {err}");
                event_loop.exit();
                return;
            }
        };

        self.session.set_scale_factor(scale);
        self.session
            .resize(surface_config.width, surface_config.height);

        self.gpu = Some(GpuWindowState {
            window,
            surface,
            surface_config,
            renderer,
        });
        self.sync_window_metadata();
        self.request_redraw();
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        let matches_window = self
            .gpu
            .as_ref()
            .is_some_and(|g| g.window.id() == window_id);
        if !matches_window {
            return;
        }

        let now = self.now_ms();
        match event {
            WindowEvent::CloseRequested => {
                event_loop.exit();
            }
            WindowEvent::Resized(new_size) => {
                let w = new_size.width.max(1);
                let h = new_size.height.max(1);
                if let Some(gpu) = &mut self.gpu {
                    gpu.surface_config.width = w;
                    gpu.surface_config.height = h;
                    gpu.renderer
                        .configure_surface(&gpu.surface, &gpu.surface_config);
                }
                self.session.resize(w, h);
                self.sync_window_metadata();
                self.request_redraw();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                if self.session.set_scale_factor(scale_factor) {
                    self.sync_window_metadata();
                    self.request_redraw();
                }
            }
            WindowEvent::ModifiersChanged(new_mods) => {
                self.modifiers = new_mods.state();
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if let Some(chord) = winit_key_to_chord(&event, self.modifiers) {
                    match self.session.dispatch_intent(EditIntent::KeyChord(chord), now) {
                        Ok(changed) => {
                            if changed {
                                self.sync_window_metadata();
                                self.request_redraw();
                            }
                        }
                        Err(err) => tracing::warn!("keyboard dispatch error: {err}"),
                    }
                }
            }
            WindowEvent::Ime(ime) => {
                if let Some(intent) = ime_to_intent(&ime, None) {
                    match self.session.dispatch_intent(intent, now) {
                        Ok(changed) => {
                            if changed {
                                self.sync_window_metadata();
                                self.request_redraw();
                            }
                        }
                        Err(err) => tracing::warn!("IME dispatch error: {err}"),
                    }
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor_pos = Some(position);
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                if let Some(pos) = self.cursor_pos {
                    match self
                        .session
                        .handle_overlay_pointer_down(pos.x as f32, pos.y as f32, now)
                    {
                        Ok(true) => {
                            self.sync_window_metadata();
                            self.request_redraw();
                        }
                        Ok(false) if !self.session.has_active_overlay() => {
                            if let Some(intent) = mouse_to_intent(
                                pos.x,
                                pos.y,
                                self.session.atlas(),
                                self.session.frame(),
                                self.session.workspace(),
                            ) {
                                match self.session.dispatch_intent(intent, now) {
                                    Ok(changed) => {
                                        if changed {
                                            self.sync_window_metadata();
                                            self.request_redraw();
                                        }
                                    }
                                    Err(err) => tracing::warn!("mouse dispatch error: {err}"),
                                }
                            }
                        }
                        Ok(false) => {}
                        Err(err) => tracing::warn!("overlay pointer dispatch error: {err}"),
                    }
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let lines = mouse_wheel_to_lines(delta, self.session.atlas().cell_height);
                match self.session.wheel_scroll(lines, now) {
                    Ok(true) => {
                        self.sync_window_metadata();
                        self.request_redraw();
                    }
                    Ok(false) => {}
                    Err(err) => tracing::warn!("wheel scroll error: {err}"),
                }
            }
            WindowEvent::RedrawRequested => {
                let polled = self.session.poll_system(now).unwrap_or(false);
                let ticked = self.session.tick_timeouts(now).unwrap_or(false);
                if polled || ticked {
                    self.sync_window_metadata();
                }
                let (width, height, render_res) = {
                    let Some(gpu) = &mut self.gpu else {
                        return;
                    };
                    let w = gpu.surface_config.width;
                    let h = gpu.surface_config.height;
                    let (frame, atlas) = self.session.frame_and_atlas_mut();
                    let res = gpu.renderer.render_to_surface(
                        &gpu.surface,
                        w,
                        h,
                        frame,
                        atlas,
                    );
                    (w, h, res)
                };
                if let Err(err) = render_res {
                    match err {
                        crate::renderer::OffscreenTargetError::SurfaceReconfigureNeeded => {
                            if let Some(gpu) = &mut self.gpu {
                                gpu.surface_config.width = width;
                                gpu.surface_config.height = height;
                                gpu.renderer
                                    .configure_surface(&gpu.surface, &gpu.surface_config);
                            }
                            self.request_redraw();
                        }
                        other => tracing::warn!("render frame skipped: {other}"),
                    }
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = self.now_ms();
        let polled = self.session.poll_system(now).unwrap_or(false);
        let ticked = self.session.tick_timeouts(now).unwrap_or(false);
        if polled || ticked {
            self.sync_window_metadata();
            self.request_redraw();
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(
            Instant::now() + Duration::from_millis(50),
        ));
    }
}
