#version 450

struct Instance {
    vec4 bounds; // origin and size in framebuffer pixels
    vec4 field;  // normalized atlas origin and size, zero for solid quads
    vec3 color;
    uint layer;
};
layout(std430, set = 0, binding = 3) readonly buffer Quads { Instance instances[]; };
layout(push_constant) uniform Parameters { vec2 extent; };

layout(location = 0) out vec2 uv;
layout(location = 1) out flat vec4 ink;
layout(location = 2) out flat uvec2 field_source;

const vec2 corners[6] = vec2[6](vec2(0, 0), vec2(1, 0), vec2(1, 1), vec2(0, 0), vec2(1, 1), vec2(0, 1));

void main() {
    Instance item = instances[gl_InstanceIndex];
    vec2 at = corners[gl_VertexIndex];
    vec2 pixel = item.bounds.xy + at * item.bounds.zw;
    gl_Position = vec4(2.0 * pixel / extent - 1.0, 0.0, 1.0);
    uv = item.field.xy + at * item.field.zw;
    ink = vec4(item.color, 1.0);
    field_source = uvec2(item.field.z > 0.0 ? 1u : 0u, item.layer);
}
