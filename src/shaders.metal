#include <metal_stdlib>
using namespace metal;

// Must match `Quad` in renderer.rs.
struct Quad {
    packed_float2 pos;
    packed_float2 size;
    packed_float2 uv;
    uchar4 color;
    uint kind;
};

struct Fragment {
    float4 position [[position]];
    float2 uv;
    float2 local;
    float4 color [[flat]];
    float height [[flat]];
    uint kind [[flat]];
};

vertex Fragment quad_vertex(uint corner [[vertex_id]],
                            uint index [[instance_id]],
                            const device Quad *quads [[buffer(0)]],
                            constant float2 &viewport [[buffer(1)]]) {
    const device Quad &q = quads[index];
    float2 offset = float2(corner & 1, corner >> 1) * float2(q.size);
    float2 p = (float2(q.pos) + offset) / viewport;

    Fragment out;
    out.position = float4(p.x * 2 - 1, 1 - p.y * 2, 0, 1);
    out.uv = float2(q.uv) + offset;
    out.local = offset;
    float4 c = float4(q.color) / 255;
    out.color = float4(c.rgb * c.a, c.a);
    out.height = q.size[1];
    out.kind = q.kind;
    return out;
}

fragment float4 quad_fragment(Fragment in [[stage_in]],
                              texture2d<float> mask [[texture(0)]],
                              texture2d<float> images [[texture(1)]]) {
    switch (in.kind) {
        case 1:
            return in.color * mask.read(uint2(in.uv)).r;
        case 2:
            return images.read(uint2(in.uv));
        case 3: {
            // Curly underline: one wave per eight stroke widths, uv.x continues across cells.
            float stroke = in.height / 4;
            float wave = sin(in.uv.x / (stroke * 8) * 2 * M_PI_F) * stroke;
            float dist = abs(in.local.y - in.height / 2 - wave);
            return in.color * saturate(stroke / 2 - dist + 0.5);
        }
        default:
            return in.color;
    }
}
