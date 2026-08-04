use glam::UVec2;
use wgpu::util::DeviceExt;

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

const WIDTH: usize = 512;
const HEIGHT: usize = 512;
const GROUP_SIZE: usize = 8;

const BUFFER_SIZE: usize = WIDTH * HEIGHT;

fn main() {
	// wgpu uses `log` for all of our logging, so we initialize a logger with the `env_logger` crate.
	env_logger::init();
	
	let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
	
	let adapter = pollster::block_on(
		instance.request_adapter(&wgpu::RequestAdapterOptions::default())
	).expect("Failed to find an appropriate adapter");
	
	// This shader uses immediates so the corresponding wgpu feature and limit must be requested.
	let (device, queue) = pollster::block_on(
		adapter.request_device(&wgpu::DeviceDescriptor::default()),
	).expect("Failed to create device");
	
	// Use the generated bindings to create the pipeline.
	let overrides = shader::OverrideConstants { block_size: Some(GROUP_SIZE as i32) };
	let pipeline = shader::compute::create_main_pipeline(&device, &overrides);
	
	// Two buffers. One with random initial data, and other uninitialized.
	let uniforms_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
		label: Some("Buffer 1"),
		usage: wgpu::BufferUsages::UNIFORM,
		contents: &bytemuck::bytes_of(&shader::Uniforms {
			size: UVec2::new(WIDTH as u32, HEIGHT as u32),
		})
	});
	
	// Two storage buffers. One with random initial data, and other uninitialized.
	let init_data: [u32; BUFFER_SIZE] = std::array::from_fn(|_| if rand::random() { 1 } else { 0 });
	let init_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
		label: Some("Storage buffer 1"),
		usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
		contents: &bytemuck::cast_slice(init_data.as_slice()),
	});
	let next_buffer = device.create_buffer(&wgpu::BufferDescriptor {
		label: Some("Storage buffer 2"),
		size: init_buffer.size(),
		usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
		mapped_at_creation: false,
	});
	
	// Readback buffer for reading compute results
	let readback_buffer = device.create_buffer(&wgpu::BufferDescriptor {
		label: Some("Readback buffer"),
		usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
		size: init_buffer.size(),
		mapped_at_creation: false,
	});
	
	let bind_group_uniform = shader::bind_groups::BindGroup0::from_bindings(
		&device,
		shader::bind_groups::BindGroupLayout0 {
			uniforms: uniforms_buffer.as_entire_buffer_binding(),
		},
	);
	
	// Prepare bind groups using generated types. We need two for buffer swapping.
	let bind_groups_storage = [
		shader::bind_groups::BindGroup1::from_bindings(
			&device,
			shader::bind_groups::BindGroupLayout1 {
				current: init_buffer.as_entire_buffer_binding(),
				next: next_buffer.as_entire_buffer_binding(),
			},
		),
		shader::bind_groups::BindGroup1::from_bindings(
			&device,
			shader::bind_groups::BindGroupLayout1 {
				current: next_buffer.as_entire_buffer_binding(),
				next: init_buffer.as_entire_buffer_binding(),
			},
		)
	];
	
	let storage_buffers = [init_buffer, next_buffer];
	
	let mut index = 0;
	
	loop {
		let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
		
		let mut compute_pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
		compute_pass.set_pipeline(&pipeline);
		// Use this function to ensure all bind groups are set.
		shader::set_bind_groups(&mut compute_pass, &bind_group_uniform, &bind_groups_storage[index]);
		compute_pass.dispatch_workgroups((WIDTH / GROUP_SIZE) as u32, (HEIGHT / GROUP_SIZE) as u32, 1);
		drop(compute_pass);
		
		encoder.copy_buffer_to_buffer(
			&storage_buffers[index],
			0,
			&readback_buffer,
			0,
			readback_buffer.size(),
		);
		
		encoder.map_buffer_on_submit(&readback_buffer, wgpu::MapMode::Read, .., |result| {
			result.expect("Failed to map buffer");
		});
		
		let submission = queue.submit(Some(encoder.finish()));
		
		// Wait for submission to be completed and buffer to be mapped
		device.poll(wgpu::PollType::Wait {
			submission_index: Some(submission),
			timeout: None,
		}).unwrap();
		
		print_state(bytemuck::cast_slice(&readback_buffer.get_mapped_range(..).unwrap()));
		readback_buffer.unmap();
		
		// Swap buffers and bindgroups
		index = if index == 0 { 1 } else { 0 };
		
		std::thread::sleep(std::time::Duration::from_millis(250));
	}
}

fn print_state(data: &[u32]) {
	let mut output = String::new();
	
	for y in 0..24 {
		for x in 0..80 {
			output += if data[y as usize * WIDTH + x as usize] != 0 { "#" } else { "." };
		}
		output += "\n";
	}
	
	println!("\n{}", output.trim());
}
