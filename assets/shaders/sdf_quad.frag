#version 450

layout(set = 0, binding = 2) uniform sampler2D field;
layout(push_constant) uniform Paint {
    layout(offset = 8) float red;
    float green;
    float blue;
};
layout(location = 0) in vec2 uv;
layout(location = 0) out vec4 color;

void main() {
    float distance = texture(field, uv).r;
    float aa = max(0.5 * fwidth(distance), 0.5 / 255.0);
    color = vec4(red, green, blue, smoothstep(0.5 - aa, 0.5 + aa, distance));
}
