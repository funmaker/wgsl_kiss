use std::f32::consts::PI;
use std::sync::Arc;
use std::time::Instant;
use glam::{Mat4, Vec2, Vec3, Vec4};
use wgpu::util::DeviceExt;
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, OwnedDisplayHandle};
use winit::window::{Window, WindowId};

// Most of this is copied from official basic wgpu examples. The wgsl_kiss specific lines use
// shader::* module, mostly in AppState::new and AppState::render


// Normally, you should output your build artifacts to $OUT_DIR folder and then use
// include! to access it from code.
// However, to allow inspecting generated code from repo, this example outputs generated
// code to src/ folder instead.

// #[allow(dead_code)]
// mod shader {
//   include!(concat!(env!("OUT_DIR"), "/shader.rs"));
// }

#[allow(dead_code)]
mod shader;

struct AppState {
	window: Arc<Window>,
	instance: wgpu::Instance,
	device: wgpu::Device,
	queue: wgpu::Queue,
	size: winit::dpi::PhysicalSize<u32>,
	surface: wgpu::Surface<'static>,
	surface_format: wgpu::TextureFormat,
	pipeline: wgpu::RenderPipeline,
	bind_group0: shader::bind_groups::BindGroup0,
	bind_group1: shader::bind_groups::BindGroup1,
	uniforms_buffer: wgpu::Buffer,
	vertex_buffer: wgpu::Buffer,
	start_time: Instant,
}

impl AppState {
	async fn new(window: Arc<Window>, display: OwnedDisplayHandle) -> Self {
		// Standard wgpu initialization
		let instance = wgpu::Instance::new(
			wgpu::InstanceDescriptor::new_with_display_handle(Box::new(display)),
		);
		
		let adapter = instance
			.request_adapter(&wgpu::RequestAdapterOptions::default())
			.await
			.expect("Failed to find an appropriate adapter");
		
		// This shader uses immediates so the corresponding wgpu feature and limit must be requested.
		let (device, queue) = adapter
			.request_device(&wgpu::DeviceDescriptor {
				label: Some("Main Device"),
				required_features: wgpu::Features::IMMEDIATES,
				required_limits: wgpu::Limits {
					max_immediate_size: size_of::<shader::Immediates>() as u32,
					..Default::default()
				},
				..Default::default()
			})
			.await
			.expect("Failed to create device");
		
		let size = window.inner_size();
		
		let surface = instance.create_surface(window.clone()).expect("Failed to create surface");
		let cap = surface.get_capabilities(&adapter);
		let surface_format = cap.formats[0];
		
		// Use the generated bindings to create the pipeline.
		let module = shader::create_shader_module(&device);
		let render_pipeline_layout = shader::create_pipeline_layout(&device);
		
		// Set overrideable constant values or use shader defaults if None.
		let overrides = shader::OverrideConstants {
			show_uv: false,
		};
		
		let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
			label: Some("Render Pipeline"),
			layout: Some(&render_pipeline_layout),
			vertex: shader::vertex_state(
				&module,
				&shader::vs_main_entry(wgpu::VertexStepMode::Vertex, &overrides),
			),
			fragment: Some(shader::fragment_state(
				&module,
				&shader::fs_main_entry([Some(surface_format.into())], &overrides),
			)),
			primitive: wgpu::PrimitiveState::default(),
			depth_stencil: None,
			multisample: wgpu::MultisampleState::default(),
			cache: Default::default(),
			multiview_mask: None,
		});
		
		// Create a checkerboard texture.
		let texture_data: [[[u8; 4]; 128]; 128] = std::array::from_fn(|y| std::array::from_fn(|x| {
			if (x % 16 >= 8) ^ (y % 16 >= 8) {
				[255_u8, 255_u8, 255_u8, 255_u8]
			} else {
				[0_u8, 0_u8, 0_u8, 0_u8]
			}
		}));
		let texture = device.create_texture_with_data(
			&queue,
			&wgpu::TextureDescriptor {
				label: None,
				size: wgpu::Extent3d {
					width: texture_data[0].len() as u32,
					height: texture_data.len() as u32,
					depth_or_array_layers: 1,
				},
				mip_level_count: 1,
				sample_count: 1,
				dimension: wgpu::TextureDimension::D2,
				format: wgpu::TextureFormat::Rgba8Unorm,
				usage: wgpu::TextureUsages::TEXTURE_BINDING,
				view_formats: &[],
			},
			wgpu::util::TextureDataOrder::LayerMajor,
			texture_data.as_flattened().as_flattened(),
		);
		
		let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
		let sampler = device.create_sampler(&wgpu::SamplerDescriptor::default());
		
		// Use the generated types to ensure the correct bind group is assigned to each slot.
		let bind_group0 = shader::bind_groups::BindGroup0::from_bindings(
			&device,
			shader::bind_groups::BindGroupLayout0 {
				color_texture: &view,
				color_sampler: &sampler,
			},
		);
		
		let uniforms_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
			label: Some("Uniforms"),
			usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
			contents: bytemuck::bytes_of(&shader::Uniforms {
				proj_mat: glam::camera::lh::proj::directx::perspective(90.0 / 180.0 * PI, size.width as f32 / size.height as f32, 0.1, 100.0),
				view_mat: glam::camera::lh::view::look_at_mat4(Vec3::new(0.0, 0.0, -2.0), Vec3::new(0.0, 0.0, 0.0), Vec3::Y),
			}),
		});
		
		let bind_group1 = shader::bind_groups::BindGroup1::from_bindings(
			&device,
			shader::bind_groups::BindGroupLayout1 {
				uniforms: uniforms_buffer.as_entire_buffer_binding(),
			},
		);
		
		// Initialize the vertex buffer based on the expected input structs.
		let vertex_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
			label: Some("Vertex Buffer"),
			usage: wgpu::BufferUsages::VERTEX,
			contents: bytemuck::cast_slice(&[
				shader::VertexInput { position: Vec2::new(0.0, 1.0).rotate_angle(  0.0 / 180.0 * PI).extend(0.0) },
				shader::VertexInput { position: Vec2::new(0.0, 1.0).rotate_angle(120.0 / 180.0 * PI).extend(0.0) },
				shader::VertexInput { position: Vec2::new(0.0, 1.0).rotate_angle(240.0 / 180.0 * PI).extend(0.0) },
			]),
		});
		
		let state = Self {
			window,
			instance,
			device,
			queue,
			size,
			surface,
			surface_format,
			pipeline,
			bind_group0,
			bind_group1,
			uniforms_buffer,
			vertex_buffer,
			start_time: Instant::now(),
		};
		
		// Configure surface for the first time
		state.configure_surface();
		
		state
	}
	
	fn configure_surface(&self) {
		let surface_config = wgpu::SurfaceConfiguration {
			usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
			format: self.surface_format,
			color_space: wgpu::SurfaceColorSpace::Auto,
			// Request compatibility with the sRGB-format texture view we‘re going to create later.
			view_formats: vec![self.surface_format.add_srgb_suffix()],
			alpha_mode: wgpu::CompositeAlphaMode::Auto,
			width: self.size.width,
			height: self.size.height,
			desired_maximum_frame_latency: 2,
			present_mode: wgpu::PresentMode::AutoVsync,
		};
		self.surface.configure(&self.device, &surface_config);
	}
	
	fn resize(&mut self, new_size: winit::dpi::PhysicalSize<u32>) {
		self.size = new_size;
		
		// reconfigure the surface
		self.configure_surface();
		
		// Update uniforms
		self.queue.write_buffer(&self.uniforms_buffer, 0, bytemuck::bytes_of(&shader::Uniforms {
			proj_mat: glam::camera::lh::proj::directx::perspective(90.0 / 180.0 * PI, new_size.width as f32 / new_size.height as f32, 0.1, 100.0),
			view_mat: glam::camera::lh::view::look_at_mat4(Vec3::new(0.0, 0.0, -2.0), Vec3::new(0.0, 0.0, 0.0), Vec3::Y),
		}))
	}
	
	fn render(&mut self) {
		// Create texture view.
		// NOTE: We must handle Timeout because the surface may be unavailable
		// (e.g., when the window is occluded on macOS).
		let surface_texture = match self.surface.get_current_texture() {
			wgpu::CurrentSurfaceTexture::Success(texture) => texture,
			wgpu::CurrentSurfaceTexture::Occluded | wgpu::CurrentSurfaceTexture::Timeout => return,
			wgpu::CurrentSurfaceTexture::Suboptimal(texture) => {
				drop(texture);
				self.configure_surface();
				return;
			}
			wgpu::CurrentSurfaceTexture::Outdated => {
				self.configure_surface();
				return;
			}
			wgpu::CurrentSurfaceTexture::Validation => {
				unreachable!("No error scope registered, so validation errors will panic")
			}
			wgpu::CurrentSurfaceTexture::Lost => {
				self.surface = self.instance.create_surface(self.window.clone()).expect("Failed to create surface");
				self.configure_surface();
				return;
			}
		};
		let texture_view = surface_texture
			.texture
			.create_view(&wgpu::TextureViewDescriptor {
				// Without add_srgb_suffix() the image we will be working with
				// might not be "gamma correct".
				format: Some(self.surface_format.add_srgb_suffix()),
				..Default::default()
			});
		
		let mut encoder = self.device.create_command_encoder(&Default::default());
		let mut render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
			label: None,
			color_attachments: &[Some(wgpu::RenderPassColorAttachment {
				view: &texture_view,
				depth_slice: None,
				resolve_target: None,
				ops: wgpu::Operations {
					load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
					store: wgpu::StoreOp::Store,
				},
			})],
			depth_stencil_attachment: None,
			timestamp_writes: None,
			occlusion_query_set: None,
			multiview_mask: None,
		});
		
		render_pass.set_pipeline(&self.pipeline);
		
		// Use this function to ensure all bind groups are set.
		shader::set_bind_groups(&mut render_pass, &self.bind_group0, &self.bind_group1);
		
		// Draw animated triangle
		let time = self.start_time.elapsed().as_secs_f32();
		render_pass.set_immediates(
			0,
			bytemuck::bytes_of(&shader::Immediates {
				model_mat: Mat4::from_rotation_y(time),
				tint: Vec4::new(0.0, 0.0, 0.0, 0.0),
			}),
		);
		render_pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
		render_pass.draw(0..3, 0..1);
		
		// End the renderpass.
		drop(render_pass);
		
		// Submit the command in the queue to execute
		self.queue.submit([encoder.finish()]);
		self.window.pre_present_notify();
		self.queue.present(surface_texture);
	}
}

enum App {
	Initializing,
	Ready(AppState),
}

impl ApplicationHandler<()> for App {
	fn resumed(&mut self, event_loop: &ActiveEventLoop) {
		if matches!(self, App::Initializing) {
			let window = Arc::new(
				event_loop.create_window(Window::default_attributes().with_title("wgsl_kiss Graphics Example"))
				          .expect("Failed to create window")
			);
			
			let state = pollster::block_on(AppState::new(window.clone(), event_loop.owned_display_handle()));
			*self = App::Ready(state);
			
			window.request_redraw();
		}
	}
	
	fn window_event(
		&mut self,
		event_loop: &ActiveEventLoop,
		_window_id: WindowId,
		event: WindowEvent,
	) {
		if let App::Ready(app) = self {
			match event {
				WindowEvent::CloseRequested => {
					println!("The close button was pressed; stopping");
					event_loop.exit();
				}
				WindowEvent::RedrawRequested => {
					app.render();
					// Emits a new redraw requested event.
					app.window.request_redraw();
				}
				WindowEvent::Resized(physical_size) => {
					app.resize(physical_size);
					app.window.request_redraw();
				}
				_ => {}
			}
		}
	}
}

fn main() {
	// wgpu uses `log` for all of our logging, so we initialize a logger with the `env_logger` crate.
	env_logger::init();
	
	let event_loop = EventLoop::new().expect("Failed to create event loop");
	
	// Keep running event loop even if there is no new events to process
	event_loop.set_control_flow(ControlFlow::Poll);
	
	let mut app = App::Initializing;
	event_loop.run_app(&mut app).expect("Failed to start event loop");
}
