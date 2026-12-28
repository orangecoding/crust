// Shows the window's picture falling into a black hole, or blown to pixels. `t` runs from 0, the
// untouched window, to 1, nothing left. Appearing is the same thing backwards.
#include <metal_stdlib>
using namespace metal;

// Must match `Uniforms` in stage.rs. All lengths in pixels, positions from the window's corner.
struct Stage {
    float2 origin;   // of the picture that is drawn
    float2 extent;   // of the picture that is drawn
    float2 size;     // of the window
    float2 shift;    // from the upper left corner of the terminal to what is seen of it
    float top;       // height of the tab bar
    float bottom;    // height of the status bar
    float corner;    // radius of the window's corners
    float t;
    float alpha;
    float seed;
    float piece;     // side of the squares the window is blown to
    float columns;   // how many of them are next to each other
};

struct Scene {
    texture2d<float> tabs [[texture(0)]];
    texture2d<float> terminal [[texture(1)]];
    texture2d<float> status [[texture(2)]];
};

// The window at a point, transparent outside of it.
static float4 window_at(float2 p, constant Stage &s, Scene scene) {
    constexpr sampler smooth(coord::pixel, address::clamp_to_edge, filter::linear);
    float2 half_size = s.size / 2;
    float2 q = abs(p - half_size) - half_size + s.corner;
    float outside = length(max(q, 0)) + min(max(q.x, q.y), 0.0) - s.corner;
    if (outside > 0.5) return 0;
    float4 c;
    if (p.y < s.top) c = scene.tabs.sample(smooth, p);
    else if (p.y < s.size.y - s.bottom) c = scene.terminal.sample(smooth, p - float2(0, s.top) + s.shift);
    else c = scene.status.sample(smooth, p - float2(0, s.size.y - s.bottom));
    return c * saturate(0.5 - outside);
}

static float hash(float2 p) {
    float3 q = fract(float3(p.xyx) * 0.1031);
    q += dot(q, q.yzx + 33.33);
    return fract((q.x + q.y) * q.z);
}

static float2 hash2(float2 p) {
    return float2(hash(p), hash(p + 71.7));
}

static float noise(float2 p) {
    float2 i = floor(p), f = p - i;
    f = f * f * (3 - 2 * f);
    return mix(mix(hash(i), hash(i + float2(1, 0)), f.x),
               mix(hash(i + float2(0, 1)), hash(i + 1), f.x), f.y);
}

static float clouds(float2 p) {
    float sum = 0, weight = 0.5;
    for (int i = 0; i < 4; i++) {
        sum += weight * noise(p);
        p = float2x2(1.6, 1.2, -1.2, 1.6) * p;
        weight /= 2;
    }
    return sum;
}

// The color of something glowing, from dark red over orange to a bluish white.
static float3 glow(float heat) {
    float3 c = mix(float3(0.55, 0.06, 0.01), float3(1.0, 0.36, 0.08), smoothstep(0.1, 0.45, heat));
    c = mix(c, float3(1.0, 0.76, 0.44), smoothstep(0.4, 0.8, heat));
    return mix(c, float3(0.92, 0.95, 1.0), smoothstep(0.8, 1.5, heat));
}

struct Point {
    float4 position [[position]];
    float2 at;
};

vertex Point stage_vertex(uint i [[vertex_id]], constant Stage &s [[buffer(0)]]) {
    float2 p = float2((i << 1) & 2, i & 2);
    Point out;
    out.position = float4(p.x * 2 - 1, 1 - p.y * 2, 0, 1);
    out.at = s.origin + p * s.extent;
    return out;
}

// MARK: Black hole

// Radii are in units of the event horizon.
constant float DISK_INNER = 2.7;
constant float DISK_OUTER = 9.0;
// From this far out light can just escape. It is the edge of the dark area one gets to see.
constant float SHADOW = 2.598;

// Light and opacity of the disk of hot gas, where a ray passes through it.
static float4 disk(float3 hit, float3 ray, float3 along, float3 across, float3 axis, float spin) {
    float r = length(hit);
    if (r < DISK_INNER || r > DISK_OUTER) return 0;
    float angle = atan2(dot(hit, across), dot(hit, along));
    // Gas further in orbits faster, which draws clumps out into long streaks.
    float turned = angle - spin * pow(3 / r, 1.5);
    float2 ring = float2(cos(turned), sin(turned));
    float streaks = clouds(float2(r * 3.4, 0) + ring * 1.7);
    streaks = 0.35 + 1.5 * streaks * streaks + 0.5 * noise(float2(r * 13, 4) + ring * 0.7);
    float density = smoothstep(DISK_INNER, DISK_INNER + 0.5, r) * (1 - smoothstep(4.5, DISK_OUTER, r));

    // Relativity makes the side that comes towards us brighter and bluer than the other one.
    float speed = sqrt(0.5 / (r - 1));
    float3 heading = normalize(cross(axis, hit));
    float shift = sqrt(1 - speed * speed) / (1 + speed * dot(heading, ray)) * sqrt(1 - 1 / r);
    float heat = 1.55 * pow(DISK_INNER / r, 0.75) * shift;
    float3 light = glow(heat) * streaks * pow(shift, 2.6) * pow(DISK_INNER / r, 1.1) * 4.2;
    return float4(light * density, saturate(density * streaks * 1.1));
}

fragment float4 hole_fragment(Point in [[stage_in]],
                              constant Stage &s [[buffer(0)]],
                              Scene scene) {
    float t = s.t;
    float2 center = s.size / 2;
    float2 p = in.at - center;
    float r = max(length(p), 0.001);
    float shorter = min(s.size.x, s.size.y);

    // The hole opens, feeds on the window, and closes.
    float open = smoothstep(0.0, 0.3, t) * (1 - smoothstep(0.78, 0.95, t));
    float unit = shorter * 0.052 * open;
    float shadow = SHADOW * unit;

    // The window falls. Something dropped from a distance R obeys r^1.5 = R^1.5 - time, which pulls
    // the near side away from the far side just as real tides do.
    float reach = length(s.size) / 2 + 2;
    float fallen = saturate((t - 0.04) / 0.74);
    fallen *= fallen;
    float einstein = shadow * 1.25;
    float bent = r - einstein * einstein / r;
    float seen = max(abs(bent), 0.001);
    float from = pow(pow(seen, 1.5) + fallen * pow(reach, 1.5) * 1.02, 2.0 / 3.0);
    // Whatever gets closer also turns faster, in a spiral with a constant pitch.
    float angle = -0.75 * log(from / seen) * smoothstep(0.0, 0.25, t);
    float2 direction = p / r * (bent < 0 ? -1.0 : 1.0);
    float2 source = float2x2(cos(angle), -sin(angle), sin(angle), cos(angle)) * direction * from;
    float4 color = window_at(center + source, s, scene);
    float heated = open * saturate(1.6 - r / (unit * 6 + 1));
    float brightness = dot(color.rgb, float3(0.3, 0.6, 0.1));
    color.rgb = mix(color.rgb, glow(0.5 + heated) * (brightness * 2.2 + 0.1 * color.a), heated * 0.85);

    // Dims what is behind, so that the light also shows in front of a white page.
    float near = r / (unit * 7 + 0.001);
    float dark = open * 0.8 * exp(-near * near);
    color = float4(color.rgb, color.a + dark * (1 - color.a));

    if (unit > 0.3 && r < unit * 12) {
        // Follows the light backwards from the eye, around the hole.
        float tilt = 0.17, roll = -0.22;
        float2 e = float2(p.x, -p.y) / unit;
        e = float2x2(cos(roll), sin(roll), -sin(roll), cos(roll)) * e;
        float3 axis = float3(0, cos(tilt), sin(tilt));
        float3 along = float3(1, 0, 0), across = cross(axis, along);
        float3 at = float3(e, 13), ray = float3(0, 0, -1);
        float momentum = length_squared(cross(at, ray));
        float spin = 5 + t * 9 + s.seed;
        float3 light = 0;
        float through = 1;
        float side = dot(at, axis);
        bool caught = false;
        for (int i = 0; i < 96; i++) {
            float d2 = length_squared(at);
            if (d2 < 1.02) {
                caught = true;
                break;
            }
            if (d2 > 200 && dot(at, ray) > 0) break;
            float step = clamp(0.14 * sqrt(d2), 0.03, 1.2);
            ray += -1.5 * momentum * at / (d2 * d2 * sqrt(d2)) * step;
            float3 next = at + ray * step;
            float now = dot(next, axis);
            if (now * side < 0) {
                float3 hit = mix(at, next, side / (side - now));
                float4 gas = disk(hit, normalize(ray), along, across, axis, spin);
                light += through * gas.rgb;
                through *= 1 - gas.a;
            }
            at = next;
            side = now;
        }
        // Where nothing comes from. The edge is known exactly, which makes it smooth.
        float b = length(e);
        color = mix(color, float4(0, 0, 0, 1), saturate((SHADOW - b) * unit + 0.5));
        // Light that went around more than once piles up in a thin ring.
        float ring = exp(-pow((b - SHADOW * 1.012) / 0.045, 2.0)) * 0.9;
        light += glow(1.1) * ring * through;
        if (!caught) light += glow(0.35) * 0.22 * exp(-abs(e.y) * 0.55 - abs(e.x) * 0.16);

        float feeding = 0.55 + 0.75 * fallen;
        light = 1 - exp(-light * feeding * smoothstep(0.1, 0.8, open));
        float gas = (1 - through) * smoothstep(0.0, 0.5, open);
        float edge = 1 - smoothstep(10.0, 12.0, b);
        color.rgb = color.rgb * (1 - gas * edge) + light * edge;
        color.a = max(color.a + gas * edge * (1 - color.a), max3(light.r, light.g, light.b) * edge * 0.9);
    }

    // The last light when it closes, and the wave that runs outwards through space.
    float2 q = p / shorter;
    float flash = exp(-pow((t - 0.925) / 0.03, 2.0));
    float star = exp(-dot(q, q) * 900) * 1.6 + exp(-abs(q.y) * 130 - abs(q.x) * 5.5)
               + 0.5 * exp(-abs(q.x) * 150 - abs(q.y) * 16) + 0.35 * exp(-length(q) * 16);
    float wave = saturate((t - 0.9) / 0.1);
    float ripple = exp(-pow((length(q) - wave * 0.55) / 0.008, 2.0)) * (1 - wave) * 0.45 * step(0.0001, wave);
    float3 last = float3(1.0, 0.9, 0.78) * star * flash + float3(0.7, 0.82, 1.0) * ripple;
    last = 1 - exp(-last * 1.6);
    color.rgb += last * (1 - color.rgb);
    color.a = max(color.a, max3(last.r, last.g, last.b));
    return min(color, 1) * s.alpha;
}

// MARK: Explosion

// How long a place has been flying, 0 to 1. The blast starts in the middle and needs a moment to
// get to the edges.
static float airborne(float distance, float dice, float t) {
    float wait = 0.05 + 0.16 * distance + 0.05 * dice;
    return saturate((t - wait) / (1 - wait));
}

struct Piece {
    float4 position [[position]];
    float2 source;
    float2 sample [[flat]];
    float loose [[flat]];
};

vertex Piece piece_vertex(uint corner [[vertex_id]],
                          uint index [[instance_id]],
                          constant Stage &s [[buffer(0)]]) {
    uint columns = uint(s.columns);
    float2 cell = float2(index % columns, index / columns);
    float2 local = float2(corner & 1, corner >> 1);
    float2 source = (cell + local) * s.piece;
    float4 dice = float4(hash2(cell + s.seed * 3.1), hash2(cell + s.seed * 3.1 + 131.7));

    float2 out = (cell + 0.5) * s.piece - s.size / 2;
    float reach = length(s.size) / 2;
    float distance = length(out) / reach;
    float f = airborne(distance, dice.x, s.t);

    // Neighbours share their edges exactly as long as nothing moves, so there are no seams.
    float2 place = source;
    if (f > 0) {
        float2 ahead = normalize(out + (dice.xy - 0.5) * reach * 0.22 + 0.001);
        // Thrown out in jets, hard at first, slowed down by the air, and pulled down in the end.
        float jet = noise(ahead * 5 + s.seed) * 0.75 + noise(ahead * 17 + s.seed) * 0.35;
        float force = (0.2 + 1.5 * jet * jet) * (0.35 + 0.9 * dice.z);
        float flight = 1 - exp(-3.4 * f);
        float2 moved = ahead * flight * force * reach * 1.15 + float2(0, f * f * reach * 0.3);
        // A few come towards the viewer.
        float near = 1 + flight * 2.6 * pow(dice.w, 9.0);
        float left = 1 - smoothstep(0.25 + 0.4 * dice.y, 0.6 + 0.4 * dice.y, f);
        float side = s.piece * near * left * (1 - 0.14 * saturate(f * 12));
        place = s.size / 2 + (out + moved) * mix(1.0, near, 0.35) + (local - 0.5) * side;
    }

    Piece o;
    float2 p = (place - s.origin) / s.extent;
    o.position = float4(p.x * 2 - 1, 1 - p.y * 2, 0, 1);
    o.source = source;
    o.sample = (cell + 0.15 + 0.7 * dice.zy) * s.piece;
    o.loose = saturate(f * 14);
    return o;
}

// Shows its part of the window, and in flight just one color out of it.
fragment float4 piece_fragment(Piece in [[stage_in]],
                               constant Stage &s [[buffer(0)]],
                               Scene scene) {
    float4 c = window_at(in.source, s, scene);
    if (in.loose > 0) {
        c = mix(c, window_at(in.sample, s, scene), in.loose);
        // Pieces of a very transparent window would be hard to see.
        c.a = min(1.0, c.a + 0.2 * in.loose * step(0.01, c.a));
    }
    return c * s.alpha;
}
