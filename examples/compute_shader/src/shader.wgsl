// Based on https://webgpu.github.io/webgpu-samples/?sample=gameOfLife

struct Uniforms {
	size: vec2u,
}

@group(0) @binding(0) var<uniform> uniforms: Uniforms;

@group(1) @binding(0) var<storage, read> current: array<u32>;
@group(1) @binding(1) var<storage, read_write> next: array<u32>;

override block_size = 8;

fn getIndex(x: u32, y: u32) -> u32 {
  let h = uniforms.size.y;
  let w = uniforms.size.x;

  return (y % h) * w + (x % w);
}

fn getCell(x: u32, y: u32) -> u32 {
  return current[getIndex(x, y)];
}

fn countNeighbors(x: u32, y: u32) -> u32 {
  return getCell(x - 1, y - 1) + getCell(x, y - 1) + getCell(x + 1, y - 1) +
         getCell(x - 1, y    ) +                     getCell(x + 1, y    ) +
         getCell(x - 1, y + 1) + getCell(x, y + 1) + getCell(x + 1, y + 1);
}

@compute @workgroup_size(block_size, block_size)
fn main(@builtin(global_invocation_id) grid: vec3u) {
  let x = grid.x;
  let y = grid.y;
  let n = countNeighbors(x, y);
  next[getIndex(x, y)] = select(u32(n == 3u), u32(n == 2u || n == 3u), getCell(x, y) == 1u);
}
