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
    float t = u_time * 0.3;

    float f = 0.0;
    float2 q = p;
    for (int k = 0; k < 3; k++) {
        q = float2(
            sin(q.y * 2.1 + t + float(k)),
            cos(q.x * 2.1 - t * 0.8 + float(k))
        ) * 0.65 + p;
        f += 0.33 * (0.5 + 0.5 * sin(q.x * 3.0 + q.y * 2.5));
    }

    float3 base = float3(0.04, 0.045, 0.075);
    float3 mid = float3(0.14, 0.19, 0.34);
    float3 hi = float3(0.45, 0.58, 0.92);

    float3 col = lerp(base, mid, smoothstep(0.2, 0.7, f));
    col = lerp(col, hi, smoothstep(0.68, 0.98, f) * 0.5);
    return float4(col, 1.0);
}
