// The first three words hold width, height and opacity. Each following
// (first, second, weight) triple is a column or row in original pixel space.
@group(0) @binding(0) var<storage, read> pixels: array<u32>;
@group(0) @binding(1) var<storage, read> axes: array<u32>;
@group(0) @binding(2) var<storage, read_write> output_pixels: array<u32>;

fn premultiplied(index: u32) -> vec4f {
    let p = unpack4x8unorm(pixels[index]);
    return vec4f(p.rgb * p.a, p.a);
}

fn sample_pin(id: vec2u) -> vec4f {
    let width = axes[0];
    let x = 3u + id.x * 3u;
    let y = 3u + (width + id.y) * 3u;
    let left = axes[x];
    let right = axes[x + 1u];
    let top = axes[y];
    let bottom = axes[y + 1u];
    let fx = bitcast<f32>(axes[x + 2u]);
    let fy = bitcast<f32>(axes[y + 2u]);
    let a = mix(premultiplied(top + left), premultiplied(top + right), fx);
    let b = mix(premultiplied(bottom + left), premultiplied(bottom + right), fx);
    return mix(a, b, fy) * bitcast<f32>(axes[2]);
}

@compute @workgroup_size(16, 16)
fn scale(@builtin(global_invocation_id) id: vec3u) {
    let width = axes[0];
    if id.x >= width || id.y >= axes[1] { return; }
    let color = sample_pin(id.xy);
    output_pixels[id.y * width + id.x] = pack4x8unorm(color.bgra);
}

@vertex
fn triangle(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let p = array(vec2f(-1., -1.), vec2f(3., -1.), vec2f(-1., 3.));
    return vec4f(p[i], 0., 1.);
}

@fragment
fn present_pin(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let id = vec2u(position.xy);
    // Two extra triples describe the inner border and premultiplied RGBA.
    let b = 3u * (1u + axes[0] + axes[1]);
    if id.x < axes[b] || id.y < axes[b+1u] || id.x >= axes[b+2u] || id.y >= axes[b+3u] {
        return unpack4x8unorm(axes[b+4u]);
    }
    return sample_pin(id);
}
