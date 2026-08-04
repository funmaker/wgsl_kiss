use std::fs;
use std::error::Error;
use wgsl_kiss::{demangle_identity, Module, ModulePath, WriteOptions, MatrixVectorTypes};

fn main() -> Result<(), Box<dyn Error>> {
	let wgsl_file = "src/shader.wgsl";
	println!("cargo::rerun-if-changed={wgsl_file}");
	
	let options = WriteOptions {
		derive_bytemuck_vertex: true,
		derive_bytemuck_host_shareable: true,
		matrix_vector_types: MatrixVectorTypes::Glam,
		rustfmt: true,
		validate: Some(Default::default()),
		..Default::default()
	};
	
	let wgsl_source = fs::read_to_string(&wgsl_file)?;
	let mut root = Module::default();
	root.add_shader_module(
		&wgsl_source,
		None,
		options,
		ModulePath::default(),
		demangle_identity,
	)?;
	
	let output = root.to_generated_bindings(options);
	
	// Normally, you should output your build artifacts to $OUT_DIR folder.
	// However, to allow inspecting generated code from repo, this build script outputs generated
	// code to src/ folder instead.
	
	// let out_dir = PathBuf::from(env::var("OUT_DIR")?);
	// fs::write(out_dir.join("shader.rs"), output)?;
	fs::write("src/shader.rs", decorate_generated_file_in_src(&output))?;
	
	Ok(())
}

fn decorate_generated_file_in_src(content: &str) -> String {
	format!("\
		// ***************************\n\
		//       Generated file\n\
		//        Do not edit!\n\
		// ***************************\n\
		\n\
		{content}
	")
}
