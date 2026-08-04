struct VertexInput {
    @location(0) position: vec3<f32>,
};

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) tex_coords: vec2<f32>
};

struct Uniforms {
	proj_mat: mat4x4f,
	view_mat: mat4x4f,
}

struct Immediates {
	model_mat: mat4x4f,
	tint: vec4f,
}

@group(0) @binding(0)
var color_texture: texture_2d<f32>;
@group(0) @binding(1)
var color_sampler: sampler;

@group(1) @binding(0)
var<uniform> uniforms: Uniforms;

var<immediate> immediates: Immediates;

override show_uv: bool;

@vertex
fn vs_main(in: VertexInput) -> VertexOutput {
	var mvp = uniforms.proj_mat * uniforms.view_mat * immediates.model_mat;
	var pos = vec4(in.position.xyz, 1.0);

    var out: VertexOutput;
    out.position = mvp * pos;
    out.tex_coords = in.position.xy * 0.5 + 0.5;
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let color = textureSample(color_texture, color_sampler, in.tex_coords);
    if show_uv {
        return vec4(in.tex_coords, 0.0, 1.0);
    } else {
        return color + immediates.tint;
    }
}
