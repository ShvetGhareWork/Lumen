cbuffer Params : register(b0) {
    float u_time;
    float u_aspect;
    float2 u_resolution;
};

struct VSOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

float4 ps_main(VSOut i) : SV_Target {
    float2 p = (i.uv - 0.5) * float2(u_aspect, 1.0);
    float t = u_time * 0.25;

    float band1 = sin(p.x * 2.4 + t + sin(p.y * 1.8 - t * 0.6));
    float band2 = cos(p.x * 1.7 - t * 0.8 + cos(p.y * 2.3 + t * 0.4));
    float v = saturate(0.5 + 0.3 * band1 + 0.25 * band2);

    float3 night = float3(0.03, 0.04, 0.07);
    float3 slate = float3(0.09, 0.14, 0.28);
    float3 aurora = float3(0.24, 0.52, 0.72);
    float3 ember = float3(0.48, 0.61, 0.98);

    float3 col = lerp(night, slate, smoothstep(0.15, 0.65, v));
    col = lerp(col, aurora, smoothstep(0.55, 0.95, v) * 0.45);
    float glow = exp(-dot(p * float2(0.9, 1.3), p * float2(0.9, 1.3)) * 2.2);
    col += ember * glow * 0.18 * (0.6 + 0.4 * sin(t));
    return float4(col, 1.0);
}
