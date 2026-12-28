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
    float t = u_time * 0.22;

    float r = length(p);
    float a = atan2(p.y, p.x);

    float rings = sin(r * 14.0 - t * 2.0 + sin(a * 3.0 + t) * 0.8);
    float halo = exp(-abs(r - 0.36) * 6.5);
    float core = exp(-r * 3.2);

    float3 bg = float3(0.035, 0.04, 0.065);
    float3 indigo = float3(0.18, 0.26, 0.55);
    float3 accent = float3(0.49, 0.61, 1.0);

    float3 col = bg;
    col += indigo * (0.5 + 0.5 * rings) * halo * 0.65;
    col += accent * core * 0.28;
    return float4(col, 1.0);
}
