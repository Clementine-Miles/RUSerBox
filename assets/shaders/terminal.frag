#version 450

layout(set = 0, binding = 2) uniform sampler2DArray atlas;
layout(push_constant) uniform Parameters { layout(offset = 8) float field_range; };
layout(location = 0) in vec2 uv;
layout(location = 1) in flat vec4 ink;
layout(location = 2) in flat uvec2 field_source;
layout(location = 0) out vec4 color;

void main() {
    // Evaluate the derivative before branching on the non-uniform instance flag.
    vec2 scale = fwidth(uv * vec2(textureSize(atlas, 0).xy));
    float coverage = 1.0;
    if (field_source.x != 0u) {
        vec3 fields = texture(atlas, vec3(uv, float(field_source.y))).rgb;
        float median = max(min(fields.r, fields.g), min(max(fields.r, fields.g), fields.b));
        coverage = clamp(0.5 + (median - 0.5) * (2.0 * field_range) / max(max(scale.x, scale.y), 0.01), 0.0, 1.0);
    }
    color = vec4(ink.rgb, ink.a * coverage);
}
