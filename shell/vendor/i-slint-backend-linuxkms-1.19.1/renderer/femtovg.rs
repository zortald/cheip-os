// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

use std::cell::Cell;
use std::{num::NonZeroU32, rc::Rc};

use i_slint_core::platform::PlatformError;
use i_slint_core::renderer::DrawOutcome;
use i_slint_renderer_femtovg::FemtoVGRendererExt;
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};

use glutin::{
    context::{ContextApi, ContextAttributesBuilder},
    display::GetGlDisplay,
    prelude::*,
    surface::{SurfaceAttributesBuilder, WindowSurface},
};

use crate::display::{Presenter, RenderingRotation, gbmdisplay::GbmDisplay};
use crate::drmoutput::DrmOutput;

pub struct FemtoVGRendererAdapter {
    renderer:
        i_slint_renderer_femtovg::FemtoVGRenderer<i_slint_renderer_femtovg::opengl::OpenGLBackend>,
    gbm_display: Rc<GbmDisplay>,
    /// Cheip OS: the cover panel of a foldable
    second: Option<Rc<GbmDisplay>>,
    on_second: Rc<Cell<bool>>,
    /// the panel just left, dark once the other one shows a frame
    leaving: Cell<bool>,
}

impl FemtoVGRendererAdapter {
    fn active(&self) -> &Rc<GbmDisplay> {
        self.second.as_ref().filter(|_| self.on_second.get()).unwrap_or(&self.gbm_display)
    }

    fn inactive(&self) -> Option<&Rc<GbmDisplay>> {
        if self.on_second.get() { Some(&self.gbm_display) } else { self.second.as_ref() }
    }
}

struct GlContextWrapper {
    glutin_context: glutin::context::PossiblyCurrentContext,
    glutin_surface: glutin::surface::Surface<glutin::surface::WindowSurface>,
    gbm_display: Rc<GbmDisplay>,
    second: Option<(Rc<GbmDisplay>, glutin::surface::Surface<glutin::surface::WindowSurface>)>,
    on_second: Rc<Cell<bool>>,
    /// which panel's surface the context is bound to
    bound_second: Cell<bool>,
}

impl GlContextWrapper {
    fn active(&self) -> (&Rc<GbmDisplay>, &glutin::surface::Surface<glutin::surface::WindowSurface>) {
        match &self.second {
            Some((d, s)) if self.on_second.get() => (d, s),
            _ => (&self.gbm_display, &self.glutin_surface),
        }
    }

    fn new(
        gbm_display: &Rc<GbmDisplay>,
        second: Option<&Rc<GbmDisplay>>,
        on_second: Rc<Cell<bool>>,
    ) -> Result<Self, PlatformError> {
        let (width, height) = gbm_display.drm_output.size();
        let width: std::num::NonZeroU32 = width.try_into().map_err(|_| {
            format!("Attempting to create window surface with an invalid width: {}", width)
        })?;
        let height: std::num::NonZeroU32 = height.try_into().map_err(|_| {
            format!("Attempting to create window surface with an invalid height: {}", height)
        })?;

        let display_handle = gbm_display.display_handle().unwrap();
        let window_handle = gbm_display.window_handle().unwrap();

        let gl_display = unsafe {
            glutin::display::Display::new(
                display_handle.as_raw(),
                glutin::display::DisplayApiPreference::Egl,
            )
            .map_err(|e| format!("Error creating EGL display: {e}"))?
        };

        let config_template = gbm_display.config_template_builder().build();

        let config = unsafe {
            gl_display
                .find_configs(config_template)
                .map_err(|e| format!("Error locating EGL configs: {e}"))?
                .filter(|config| gbm_display.filter_gl_config(config))
                .reduce(|accum, config| {
                    let transparency_check = config.supports_transparency().unwrap_or(false)
                        & !accum.supports_transparency().unwrap_or(false);

                    if transparency_check || config.num_samples() < accum.num_samples() {
                        config
                    } else {
                        accum
                    }
                })
                .ok_or("Unable to find suitable GL config")?
        };

        let gles_context_attributes = ContextAttributesBuilder::new()
            .with_context_api(ContextApi::Gles(Some(glutin::context::Version {
                major: 2,
                minor: 0,
            })))
            .build(Some(window_handle.as_raw()));

        let fallback_context_attributes =
            ContextAttributesBuilder::new().build(Some(window_handle.as_raw()));

        let not_current_gl_context = unsafe {
            gl_display
                .create_context(&config, &gles_context_attributes)
                .or_else(|_| gl_display.create_context(&config, &fallback_context_attributes))
                .map_err(|e| format!("Error creating EGL context: {e}"))?
        };

        let attrs = SurfaceAttributesBuilder::<WindowSurface>::new().build(
            window_handle.as_raw(),
            width,
            height,
        );

        let surface = unsafe {
            config
                .display()
                .create_window_surface(&config, &attrs)
                .map_err(|e| format!("Error creating EGL window surface: {e}"))?
        };

        let second = second.and_then(|d| {
            let (w, h) = d.drm_output.size();
            let attrs = SurfaceAttributesBuilder::<WindowSurface>::new().build(
                d.window_handle().ok()?.as_raw(),
                w.try_into().ok()?,
                h.try_into().ok()?,
            );
            match unsafe { config.display().create_window_surface(&config, &attrs) } {
                Ok(s) => Some((d.clone(), s)),
                Err(e) => {
                    eprintln!("Second panel left out, no EGL surface: {e}");
                    None
                }
            }
        });

        let context = not_current_gl_context.make_current(&surface)
        .map_err(|glutin_error: glutin::error::Error| -> PlatformError {
            format!("FemtoVG Renderer: Failed to make newly created OpenGL context current: {glutin_error}")
            .into()
    })?;

        Ok(Self {
            glutin_context: context,
            glutin_surface: surface,
            gbm_display: gbm_display.clone(),
            second,
            on_second,
            bound_second: Cell::new(false),
        })
    }
}

unsafe impl i_slint_renderer_femtovg::opengl::OpenGLInterface for GlContextWrapper {
    fn ensure_current(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let on_second = self.on_second.get();
        if !self.glutin_context.is_current() || self.bound_second.get() != on_second {
            self.bound_second.set(on_second);
            self.glutin_context.make_current(self.active().1).map_err(
                |glutin_error| -> PlatformError {
                    format!("FemtoVG: Error making context current: {glutin_error}").into()
                },
            )?;
        }
        Ok(())
    }

    fn swap_buffers(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        // Make sure the in-flight font-buffer from the previous swap_buffers call has been
        // posted to the screen.
        let (display, surface) = self.active();
        display.drm_output.wait_for_page_flip();
        surface.swap_buffers(&self.glutin_context).map_err(
            |glutin_error| -> PlatformError {
                format!("FemtoVG: Error swapping buffers: {glutin_error}").into()
            },
        )?;
        Ok(())
    }

    fn resize(
        &self,
        _width: NonZeroU32,
        _height: NonZeroU32,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        // Ignore resize requests
        Ok(())
    }

    fn get_proc_address(&self, name: &std::ffi::CStr) -> *const std::ffi::c_void {
        self.glutin_context.display().get_proc_address(name)
    }
}

impl FemtoVGRendererAdapter {
    #[allow(clippy::new_ret_no_self)]
    pub fn new(
        device_opener: &crate::DeviceOpener,
        _requested_graphics_api: Option<&i_slint_core::graphics::RequestedGraphicsAPI>,
    ) -> Result<Box<dyn crate::fullscreenwindowadapter::FullscreenRenderer>, PlatformError> {
        let drm_output = DrmOutput::new(device_opener)?;
        let egl_display = Rc::new(crate::display::gbmdisplay::GbmDisplay::new(drm_output)?);

        let on_second = Rc::new(Cell::new(false));
        let second = egl_display.second().map(Rc::new);
        let context = GlContextWrapper::new(&egl_display, second.as_ref(), on_second.clone())?;
        // only a panel the context can draw on counts
        let second = second.filter(|_| context.second.is_some());
        if let Some(d) = &second {
            let (w, h) = d.drm_output.size();
            crate::display::set_second_panel(w, h);
            eprintln!("Second panel: {w}x{h}");
        }

        let renderer = Box::new(Self {
            renderer: i_slint_renderer_femtovg::FemtoVGRenderer::new(context)?,
            gbm_display: egl_display,
            second,
            on_second,
            leaving: Cell::new(false),
        });

        eprintln!("Using FemtoVG OpenGL renderer");

        Ok(renderer)
    }
}

impl crate::fullscreenwindowadapter::FullscreenRenderer for FemtoVGRendererAdapter {
    fn as_core_renderer(&self) -> &dyn i_slint_core::renderer::Renderer {
        &self.renderer
    }

    fn render_and_present(
        &self,
        rotation: RenderingRotation,
    ) -> Result<DrawOutcome, PlatformError> {
        let outcome = self.renderer.render_transformed(
            rotation.degrees(),
            rotation.translation_after_rotation(self.size()),
            self.size(),
        )?;
        if matches!(outcome, DrawOutcome::Success) {
            self.active().present()?;
            if self.leaving.replace(false)
                && let Some(other) = self.inactive()
            {
                other.drm_output.turn_off();
            }
        }
        Ok(outcome)
    }
    fn size(&self) -> i_slint_core::api::PhysicalSize {
        let (width, height) = self.active().drm_output.size();
        i_slint_core::api::PhysicalSize::new(width, height)
    }
    fn select_panel(&self, second: bool) -> bool {
        if self.second.is_none() || self.on_second.replace(second) == second {
            return false;
        }
        self.leaving.set(true);
        true
    }
}
