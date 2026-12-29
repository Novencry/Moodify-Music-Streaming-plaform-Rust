// Everything that is not glass: fills, strokes, shadows, text, icons, images.

struct Shape {
    rect: vec4f,
    uv: vec4f,          // texture coords, or gradient direction in xy
    color: vec4f,
    color2: vec4f,
    radius: vec2f,
    stroke: f32,
    soft: f32,
    clip: vec4f,
    kind: u32,
    mask: u32,
    power: f32,
    pad: f32,
};

@group(0) @binding(3) var<storage, read> shapes: array<Shape>;
@group(1) @binding(0) var glyphs: texture_2d<f32>;
@group(1) @binding(1) var sprites: texture_2d<f32>;
@group(2) @binding(0) var image: texture_2d<f32>;

const RRECT: u32 = 0u;
const GLYPH: u32 = 1u;
const SPRITE: u32 = 2u;
const IMAGE: u32 = 3u;
const ARC: u32 = 4u;
const LINE: u32 = 5u;
// The inside of glass drawn at half resolution: premultiplied, scaled up.
const HALF: u32 = 6u;
const NV12: u32 = 7u;
const WAVES: u32 = 8u;
const DRIFT: u32 = 9u;

// Same palette and resting curves as the software wallpaper. Only the
// wave geometry and the position of the highlights change over time.
fn waves(uv: vec2f, dark: f32, m: vec4f, pixel: vec2f) -> vec3f {
    let a = mix(vec3f(228,246,255), vec3f(11,22,51), dark);
    let b = mix(vec3f(202,192,255), vec3f(33,24,88), dark);
    let c = mix(vec3f(100,155,255), vec3f(24,77,157), dark);
    let d = mix(vec3f(236,255,255), vec3f(113,217,255), dark);
    let e = mix(vec3f(131,117,248), vec3f(117,93,250), dark);
    let f = mix(vec3f(190,234,255), vec3f(8,15,40), dark);
    let x = uv.x - 0.5;
    let t = vec4f(0,1,2,3);
    let glow = (uv - vec2f(0.12 + 0.065*m.y, 0.52 + 0.045*m.w)) * vec2f(3., 2.44949);
    var col = mix(mix(a, b, dot(uv,vec2f(0.68,0.32))), c, exp(-dot(glow,glow))*0.9);
    let bend = sin(x*4.6 + t*1.6 + m*0.25);
    let v = uv.y - (0.34 + 0.15*t + bend*(0.13 + 0.012*m.wxyz)
        - x*(0.16 + t*0.04) + 0.013*m.zwxy);
    let light = 0.5 + 0.5*cos(x*6.0 + t*2.0 + m.yzwx*0.56);
    let shine = light*light;
    let edge = array<vec3f,4>(d,d,e,d);
    let base = array<vec3f,4>(c,e,f,c);
    let rim = exp(-abs(v)*45.) * (0.08 + 0.32*shine);
    let silk = exp(-max(v,vec4f(0.))*9.) * (0.12 + 0.5*shine);
    let cover = clamp(v*G.size.y + 0.5, vec4f(0.), vec4f(1.)) * (0.26 + 0.15*t);
    for (var i = 0; i < 4; i++) {
        col = mix(col, mix(base[i], edge[i], silk[i]), cover[i]);
        col = mix(col, edge[i], rim[i]);
    }
    // Screen-space dither keeps long gradients smooth without temporal noise.
    let noise = fract(52.982 * fract(dot(pixel, vec2f(0.06711056, 0.00583715)))) - 0.5;
    return (col + noise) / 255.;
}

fn spin(q: vec2f, angle: f32) -> vec2f {
    let c = cos(angle);
    let s = sin(angle);
    return vec2f(c * q.x - s * q.y, s * q.x + c * q.y);
}

// A blurred picture in motion: it turns as a whole, and three smaller copies
// of it wander over it and turn the other way. The angles start again after
// a full turn, so only whole multiples of them may be used.
fn drift(at: vec2f, size: vec2f, m: vec4f, pixel: vec2f) -> vec3f {
    // The longer side is 1 long.
    let shape = size / max(max(size.x, size.y), 1.);
    let q = (at - 0.5) * shape;
    // Bent a little, so no edge or line of the picture stays straight.
    let w = q + 0.045 * sin(q.yx * vec2f(5.3, 4.1) + m.zw);
    // Just large enough that the turning picture always covers the corners.
    let fit = 0.5 / (length(shape) * 0.5 + 0.065);
    var col = textureSampleLevel(image, samp, 0.5 + spin(w, m.x) * fit, 0.0).rgb;
    let mid = array<vec2f, 3>(
        shape * vec2f(-0.24 + 0.17 * cos(m.z), -0.16 + 0.24 * sin(m.y)),
        shape * vec2f(0.27 + 0.16 * sin(m.w), 0.20 + 0.22 * cos(m.z)),
        shape * vec2f(0.05 + 0.33 * sin(m.y), 0.30 * cos(m.w)));
    let radius = vec3f(0.46, 0.42, 0.30);
    let angle = vec3f(-m.y, m.z, -m.w) + vec3f(0.6, 2.4, 4.2);
    for (var i = 0; i < 3; i++) {
        let d = (w - mid[i]) / radius[i];
        let cover = smoothstep(1.0, 0.15, length(d)) * 0.85;
        let copy = textureSampleLevel(image, samp, 0.5 + spin(d, angle[i]) * 0.5, 0.0).rgb;
        col = mix(col, copy, cover);
    }
    // Keeps long gradients smooth, like the waves.
    let noise = fract(52.982 * fract(dot(pixel, vec2f(0.06711056, 0.00583715)))) - 0.5;
    return col + noise / 255.;
}

struct VOut {
    @builtin(position) pos: vec4f,
    @location(0) p: vec2f,
    @location(1) t: vec2f,
    @location(2) @interpolate(flat) i: u32,
};

@vertex
fn vs(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> VOut {
    let s = shapes[ii];
    let c = quad_corner(vi);
    var lo = s.rect.xy;
    var hi = s.rect.zw;
    if (s.kind == LINE) {
        let r = s.stroke + 1.0;
        lo = min(s.rect.xy, s.rect.zw) - r;
        hi = max(s.rect.xy, s.rect.zw) + r;
    } else if (s.kind == RRECT || s.kind == ARC) {
        let e = s.soft * 2.5 + 1.0;
        lo -= e;
        hi += e;
    }
    var o: VOut;
    o.p = mix(lo, hi, c);
    o.t = mix(s.uv.xy, s.uv.zw, c);
    o.pos = to_ndc(o.p);
    o.i = ii;
    return o;
}

// One color sample of an NV12 picture, whose color plane starts at `rows`.
fn chroma(at: vec2i, rows: i32) -> vec2f {
    let p = vec2i(at.x * 2, rows + at.y);
    return vec2f(textureLoad(image, p, 0).r, textureLoad(image, p + vec2i(1, 0), 0).r);
}

@fragment
fn fs(in: VOut) -> @location(0) vec4f {
    let s = shapes[in.i];
    let p = in.p;
    var cov = 1.0;
    var color = s.color;
    let center = (s.rect.xy + s.rect.zw) * 0.5;
    let half = (s.rect.zw - s.rect.xy) * 0.5;

    if (s.kind == WAVES) {
        let rgb = waves(in.t, s.color.r, s.color2, p);
        return vec4f(rgb, 1.) * s.color.a * clip_coverage(s.clip, p) * mask_coverage(s.mask, p);
    }
    if (s.kind == DRIFT) {
        let rgb = drift(in.t, s.rect.zw - s.rect.xy, s.color2, p) * s.color.rgb;
        return vec4f(rgb, 1.) * s.color.a * clip_coverage(s.clip, p) * mask_coverage(s.mask, p);
    }
    if (s.kind == NV12) {
        // The aligned Y plane is followed by interleaved CbCr at half resolution.
        // Clamp to visible texel centres so the driver padding cannot bleed in.
        let dims = vec2f(textureDimensions(image));
        let rows = i32(dims.y) / 3 * 2;
        // Drawn smaller than it is, every pixel averages the ones it covers.
        let step = (s.uv.zw - s.uv.xy) / max(s.rect.zw - s.rect.xy, vec2f(1.));
        let n = vec2i(clamp(ceil(step), vec2f(1.), vec2f(6.)));
        var y = 0.0;
        for (var j = 0; j < n.y; j++) {
            for (var i = 0; i < n.x; i++) {
                let at = in.t + ((vec2f(vec2i(i, j)) + 0.5) / vec2f(n) - 0.5) * step;
                y += textureSampleLevel(image, samp, clamp(at, s.uv.xy + 0.5, s.uv.zw - 0.5) / dims, 0.0).r;
            }
        }
        y /= f32(n.x * n.y);
        // Color has half the resolution and is blended by hand: its two
        // channels alternate, so the sampler would mix them.
        let lo = vec2i(s.uv.xy * 0.5);
        let hi = vec2i(s.uv.zw * 0.5) - 1;
        let c = in.t * 0.5 - 0.5;
        let f = fract(c);
        let a = clamp(vec2i(floor(c)), lo, hi);
        let b = clamp(vec2i(floor(c)) + 1, lo, hi);
        let uv = mix(mix(chroma(a, rows), chroma(vec2i(b.x, a.y), rows), f.x),
                     mix(chroma(vec2i(a.x, b.y), rows), chroma(b, rows), f.x), f.y);
        var u = uv.x - 128.0/255.0;
        var v = uv.y - 128.0/255.0;
        if (s.color2.x > 0.5) {
            y = (y * 255.0 - 16.0) / 219.0;
            u *= 255.0/224.0;
            v *= 255.0/224.0;
        }
        var rgb = vec3f(y + 1.5748*v, y - 0.187324*u - 0.468124*v, y + 1.8556*u);
        if (s.color2.y > 0.5) {
            rgb = vec3f(y + 1.402*v, y - 0.344136*u - 0.714136*v, y + 1.772*u);
        }
        rgb = clamp(rgb, vec3f(0.), vec3f(1.));
        return vec4f(rgb, 1.) * s.color.a * clip_coverage(s.clip, p) * mask_coverage(s.mask, p);
    }
    if (s.kind == HALF) {
        let t = textureSampleLevel(image, samp, in.t, 0.0);
        return t * clip_coverage(s.clip, p) * mask_coverage(s.mask, p);
    }
    if (s.kind == GLYPH) {
        cov = textureSampleLevel(glyphs, samp, in.t, 0.0).r;
        if (s.radius.y > 0.0) {
            let edge = s.radius.x;
            let amount = smoothstep(edge - s.radius.y, edge + s.radius.y, p.y);
            color = mix(s.color2, s.color, amount);
        }
    } else if (s.kind == SPRITE) {
        let t = textureSampleLevel(sprites, samp, in.t, 0.0);
        color = vec4f(t.rgb / max(t.a, 1e-4), t.a * s.color.a);
    } else if (s.kind == LINE) {
        let a = s.rect.xy;
        let ab = s.rect.zw - a;
        let h = clamp(dot(p - a, ab) / max(dot(ab, ab), 1e-5), 0.0, 1.0);
        let d = length(p - a - ab * h) - s.stroke;
        cov = edge_aa(d);
    } else if (s.kind == ARC) {
        // radius.x = start angle, radius.y = sweep, round caps
        let q = p - center;
        let rr = min(half.x, half.y) - s.stroke;
        var ang = atan2(q.y, q.x) - s.radius.x;
        ang = ang - floor(ang / 6.2831853) * 6.2831853;
        var d: f32;
        if (ang <= s.radius.y) {
            d = abs(length(q) - rr) - s.stroke;
        } else {
            let e0 = vec2f(cos(s.radius.x), sin(s.radius.x)) * rr;
            let e = s.radius.x + s.radius.y;
            let e1 = vec2f(cos(e), sin(e)) * rr;
            d = min(length(q - e0), length(q - e1)) - s.stroke;
        }
        cov = edge_aa(d);
        // The round cap before the start keeps the start color.
        var at = clamp(ang / max(s.radius.y, 1e-3), 0.0, 1.0);
        if (ang > s.radius.y && 6.2831853 - ang < ang - s.radius.y) {
            at = 0.0;
        }
        color = mix(s.color, s.color2, at);
    } else {
        let d = sd_squircle(p - center, half, s.radius, s.power).x;
        if (s.stroke > 0.0) {
            cov = edge_aa(abs(d + s.stroke * 0.5) - s.stroke * 0.5);
        } else if (s.soft > 0.0) {
            cov = 1.0 / (1.0 + exp(d / (s.soft * 0.42)));
        } else {
            cov = edge_aa(d);
        }
        if (s.kind == IMAGE) {
            let texels = abs(s.uv.zw - s.uv.xy) * vec2f(textureDimensions(image));
            let ratio = texels / max(half * 2.0, vec2f(1.0));
            let lod = max(log2(max(max(ratio.x, ratio.y), 0.001)), 0.0);
            let t = textureSampleLevel(image, samp, in.t, lod);
            color = vec4f(t.rgb * s.color.rgb, t.a * s.color.a);
        } else {
            let t = clamp(dot((p - s.rect.xy) / max(half * 2.0, vec2f(1.0)), s.uv.xy), 0.0, 1.0);
            color = mix(s.color, s.color2, t);
        }
    }

    let a = color.a * cov * clip_coverage(s.clip, p) * mask_coverage(s.mask, p);
    return vec4f(color.rgb * a, a);
}
