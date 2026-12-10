// rt_motion_policy.cpp - see rt_motion_policy.h for the contract.
//
// Pure C++17: no D3D12, no Windows headers. tools/rt-motion-harness compiles
// this exact file so the metric and the policy can be regression-tested
// without launching Minecraft.

#include "rt_motion_policy.h"

#include <algorithm>
#include <cmath>
#include <cstdio>
#include <vector>

namespace dx12mc {
namespace {

// ---------------------------------------------------------------------------
// Small 4x4 helpers. Row-major storage, row-vector convention (v' = v * M):
// out[j] = sum_i v[i] * m[i*4 + j]. This is exactly what HLSL `mul(rowvec, M)`
// does for a `row_major` matrix, which is what the MV compute shader uses.
// ---------------------------------------------------------------------------

inline void transformPoint(const float* m, float x, float y, float z, float w,
    float out[4]) {
    out[0] = x * m[0] + y * m[4] + z * m[8] + w * m[12];
    out[1] = x * m[1] + y * m[5] + z * m[9] + w * m[13];
    out[2] = x * m[2] + y * m[6] + z * m[10] + w * m[14];
    out[3] = x * m[3] + y * m[7] + z * m[11] + w * m[15];
}

inline bool finite4(const float* v) {
    return std::isfinite(v[0]) && std::isfinite(v[1]) && std::isfinite(v[2])
        && std::isfinite(v[3]);
}

inline bool matrixSane(const float* m) {
    if (!m) return false;
    double acc = 0.0;
    for (int i = 0; i < 16; ++i) {
        if (!std::isfinite(m[i])) return false;
        acc += (double)m[i] * (double)m[i];
    }
    return acc > 1e-12;
}

// NDC -> world, identical to the MV shader's unprojection.
inline bool unprojectNDC(const RtMotionInputs& in, float nx, float ny, float nz,
    float out[3]) {
    float c4[4];
    transformPoint(in.invVP, nx, ny, nz, 1.0f, c4);
    if (!finite4(c4)) return false;
    if (std::fabs(c4[3]) < 1e-7f) return false;
    out[0] = c4[0] / c4[3];
    out[1] = c4[1] / c4[3];
    out[2] = c4[2] / c4[3];
    return std::isfinite(out[0]) && std::isfinite(out[1]) && std::isfinite(out[2]);
}

// world -> NDC with the same guard the MV shader applies.
inline bool projectToNDC(const float* m, const float p[3], float outNdc[2]) {
    float c4[4];
    transformPoint(m, p[0], p[1], p[2], 1.0f, c4);
    if (!finite4(c4)) return false;
    if (std::fabs(c4[3]) < 1e-6f) return false;
    outNdc[0] = c4[0] / c4[3];
    outNdc[1] = c4[1] / c4[3];
    return std::isfinite(outNdc[0]) && std::isfinite(outNdc[1]);
}

inline float distance3(const float a[3], const float b[3]) {
    const float dx = a[0] - b[0];
    const float dy = a[1] - b[1];
    const float dz = a[2] - b[2];
    return std::sqrt(dx * dx + dy * dy + dz * dz);
}

// A point behind the camera reprojects to a finite but mirrored NDC, which
// would inject nonsense displacement into the max, so it must be rejected.
//
// The test is deliberately CONVENTION-FREE: instead of assuming a forward axis
// (which depends on whether the projection keeps w = +viewDepth or -viewDepth,
// and on the matrix handedness), it compares a point's clip w against the clip
// w of a reference NDC point that is known to be inside the frustum. Every
// in-frustum point shares that w sign, points behind the camera have the
// opposite one. `refW` is clip w at NDC (0,0,0).
inline bool inFrontOfCamera(const float* curVP, float refW, const float p[3]) {
    if (std::fabs(refW) < 1e-9f) return false;
    float c4[4];
    transformPoint(curVP, p[0], p[1], p[2], 1.0f, c4);
    if (!finite4(c4)) return false;
    if (std::fabs(c4[3]) < 1e-6f) return false;
    return (c4[3] > 0.0f) == (refW > 0.0f);
}

// Reference distances, in world units (Minecraft blocks). 4 blocks is the
// nearest plane that is still reachable through a 0.05 near plane without
// collapsing into the near-field asymptote; it is also the plane whose motion
// best predicts the shadow/edge ghosting the player actually notices.
constexpr float kTargetDepths[] = { 4.0f, 8.0f, 16.0f };
constexpr int kTargetCount = (int)(sizeof(kTargetDepths) / sizeof(kTargetDepths[0]));

// NDC z sweep used to discover the z -> distance mapping of *this* projection
// (it is not assumed: the mapping is measured, then interpolated in 1/d, which
// is exactly linear in NDC z for any perspective projection).
constexpr int kZSteps = 33;

// Sampling lattice per reference plane (screen NDC, kept inside the viewport).
constexpr int kLatticeX = 13;
constexpr int kLatticeY = 7;

struct DepthEntry {
    float z = 0.0f;
    float invD = 0.0f;
};

// Piecewise-linear inverse depth(z). `invD` is linear in NDC z for a
// perspective projection, so this is exact rather than approximate.
inline float invDepthAtZ(const DepthEntry* t, int n, float z) {
    if (n <= 1) return t[0].invD;
    for (int i = 0; i < n - 1; ++i) {
        const float z0 = t[i].z;
        const float z1 = t[i + 1].z;
        if ((z >= z0 && z <= z1) || (z >= z1 && z <= z0)) {
            const float dz = z1 - z0;
            const float s = std::fabs(dz) > 1e-9f ? (z - z0) / dz : 0.0f;
            return t[i].invD + s * (t[i + 1].invD - t[i].invD);
        }
    }
    return t[n - 1].invD;
}

}  // namespace

RtMotionEstimate rtMotionEstimateFromCamera(const RtMotionInputs& in) {
    RtMotionEstimate est;
    if (!matrixSane(in.curVP) || !matrixSane(in.prevVP) || !matrixSane(in.invVP)) {
        return est;
    }
    if (in.renderW == 0 || in.renderH == 0) return est;
    if (in.renderW > 16384 || in.renderH > 16384) return est;

    const float W = (float)in.renderW;
    const float H = (float)in.renderH;

    // Reference clip w for the "in front of the camera" test (see above): the
    // clip-space w of a world point that is KNOWN to be inside the frustum
    // (the unprojection of NDC 0,0,0, i.e. a point on the near depth boundary).
    float refWorld[3];
    if (!unprojectNDC(in, 0.0f, 0.0f, 0.0f, refWorld)) return est;
    float refClip[4];
    transformPoint(in.curVP, refWorld[0], refWorld[1], refWorld[2], 1.0f, refClip);
    if (!finite4(refClip)) return est;
    const float refW = refClip[3];

    // ---- 1) measure this projection's z -> distance mapping ---------------
    DepthEntry table[kZSteps];
    int n = 0;
    for (int i = 0; i < kZSteps; ++i) {
        const float z = (float)i / (float)(kZSteps - 1);
        float p[3];
        if (!unprojectNDC(in, 0.0f, 0.0f, z, p)) continue;
        if (!inFrontOfCamera(in.curVP, refW, p)) continue;
        const float d = distance3(p, in.camPos);
        if (!(d > 1e-3f) || !std::isfinite(d)) continue;
        table[n].z = z;
        table[n].invD = 1.0f / d;
        ++n;
    }
    if (n < 2) return est;   // cannot interpret this projection

    float invMin = table[0].invD;
    float invMax = table[0].invD;
    float zAtMin = table[0].z;
    float zAtMax = table[0].z;
    for (int i = 1; i < n; ++i) {
        if (table[i].invD < invMin) {
            invMin = table[i].invD;
            zAtMin = table[i].z;
        }
        if (table[i].invD > invMax) {
            invMax = table[i].invD;
            zAtMax = table[i].z;
        }
    }
    if (!(invMax > invMin + 1e-9f)) return est;   // flat / degenerate depth range

    // ---- 2) pick the NDC z of each reference distance ---------------------
    float chosenZ[kTargetCount];
    int chosen = 0;
    float nearestPlane = 0.0f;
    for (int k = 0; k < kTargetCount; ++k) {
        const float wantInvD = 1.0f / kTargetDepths[k];
        float z = 0.0f;
        float achievedD = 0.0f;
        if (wantInvD >= invMax) {
            z = zAtMax;
            achievedD = 1.0f / invMax;
        } else if (wantInvD <= invMin) {
            z = zAtMin;
            achievedD = 1.0f / invMin;
        } else {
            bool hit = false;
            for (int i = 0; i < n - 1; ++i) {
                const float lo = std::min(table[i].invD, table[i + 1].invD);
                const float hi = std::max(table[i].invD, table[i + 1].invD);
                if (wantInvD >= lo && wantInvD <= hi) {
                    const float denom = table[i + 1].invD - table[i].invD;
                    const float s = std::fabs(denom) > 1e-9f
                        ? (wantInvD - table[i].invD) / denom
                        : 0.0f;
                    z = table[i].z + s * (table[i + 1].z - table[i].z);
                    hit = true;
                    break;
                }
            }
            if (!hit) {
                z = zAtMax;
                achievedD = 1.0f / invMax;
            } else {
                const float got = invDepthAtZ(table, n, z);
                achievedD = got > 1e-6f ? 1.0f / got : kTargetDepths[k];
            }
        }
        bool duplicate = false;
        for (int j = 0; j < chosen; ++j) {
            if (std::fabs(chosenZ[j] - z) < 1e-4f) duplicate = true;
        }
        if (duplicate) continue;
        chosenZ[chosen++] = z;
        if (nearestPlane <= 0.0f || achievedD < nearestPlane) nearestPlane = achievedD;
    }
    if (chosen == 0) return est;

    // ---- 3) sample the lattice and reduce --------------------------------
    std::vector<float> mags;
    mags.reserve((size_t)chosen * kLatticeX * kLatticeY);
    for (int p = 0; p < chosen; ++p) {
        const float z = chosenZ[p];
        for (int iy = 0; iy < kLatticeY; ++iy) {
            const float ny = -0.75f + 1.5f * (float)iy / (float)(kLatticeY - 1);
            for (int ix = 0; ix < kLatticeX; ++ix) {
                const float nx = -0.9f + 1.8f * (float)ix / (float)(kLatticeX - 1);
                float world[3];
                if (!unprojectNDC(in, nx, ny, z, world)) continue;
                if (!inFrontOfCamera(in.curVP, refW, world)) continue;
                float curNdc[2];
                float prevNdc[2];
                if (!projectToNDC(in.curVP, world, curNdc)) continue;
                if (!projectToNDC(in.prevVP, world, prevNdc)) continue;
                const float mvx = (prevNdc[0] - curNdc[0]) * (0.5f * W);
                const float mvy = (prevNdc[1] - curNdc[1]) * (-0.5f * H);
                const float mag = std::sqrt(mvx * mvx + mvy * mvy);
                if (!std::isfinite(mag) || mag > 1.0e5f) continue;
                mags.push_back(mag);
            }
        }
    }
    if (mags.size() < 16) return est;

    std::sort(mags.begin(), mags.end());
    const size_t last = mags.size() - 1;
    const size_t p99 = (size_t)((double)last * 0.99 + 0.5);
    double sum = 0.0;
    for (float m : mags) sum += (double)m;

    est.valid = true;
    est.maxPx = mags[last];
    est.p99Px = mags[std::min(p99, last)];
    est.meanPx = (float)(sum / (double)mags.size());
    est.nearestPlane = nearestPlane;
    est.samples = (int)mags.size();
    est.planes = chosen;
    est.renderH = in.renderH;
    return est;
}

RtMotionDecision rtMotionPolicyUpdate(RtMotionPolicyState& st,
    const RtMotionPolicyConfig& cfg, const RtMotionEstimate& est) {
    RtMotionDecision dec;

    // Resolution scaling (2026-12-10, RR pop-in fix): the metric is in render
    // pixels, so the same camera rotation produces 2x the displacement at
    // 1440p vs 720p. Thresholds are authored for 720p and scaled by renderH so
    // the angular behaviour is identical at every resolution.
    const float resScale = (est.renderH >= 320)
        ? std::min(std::max((float)est.renderH / 720.0f, 0.5f), 2.5f)
        : 1.0f;
    const float resetPx = (cfg.resetPx > 0.0f && std::isfinite(cfg.resetPx))
        ? cfg.resetPx * resScale
        : 0.0f;

    // No metric, or the feature is switched off: never reset, clear the latch
    // and restore full accumulation. A permanently noisy image is worse than a
    // ghost, so the fallback is always "accumulate".
    if (!est.valid || resetPx <= 0.0f) {
        st.extreme = false;
        st.relax = 1.0f;
        if (st.framesSinceReset < 1000000) ++st.framesSinceReset;
        dec.extreme = false;
        dec.relax = 1.0f;
        dec.reset = false;
        return dec;
    }

    ++st.frames;
    if (st.framesSinceReset < 1000000) ++st.framesSinceReset;

    // p99 rather than max: the metric is a lattice estimate and a single
    // grazing/corner sample can spike during a normal frame (measured on the
    // harness pose jumps: max 21370 px vs p99 10484 px). The header documents
    // p99 as the outlier-resistant tunable; using max made single-sample spikes
    // hard-reset the history, which is exactly the pop-in this fix targets.
    const float m = (est.p99Px > 0.0f) ? est.p99Px : est.maxPx;
    const bool wasExtreme = st.extreme;   // latch state before this frame

    const float exitPx = resetPx * std::min(std::max(cfg.exitFraction, 0.1f), 1.0f);
    if (m >= resetPx) {
        st.extreme = true;
        ++st.aboveReset;
    } else if (st.extreme && m < exitPx) {
        st.extreme = false;
    }

    float soft = (cfg.softPx > 0.0f && std::isfinite(cfg.softPx)) ? cfg.softPx * resScale : resetPx * 0.5f;
    if (soft > resetPx) soft = resetPx;
    if (m >= soft) ++st.aboveSoft;

    // Graduated history rejection: 1.0 at the soft threshold down to 0.5 at the
    // hard-reset threshold. Never below 0.5 (that would be a de-facto reset and
    // would leave the image noisy for as long as the motion lasts).
    float relax = 1.0f;
    if (soft > 0.0f && m > soft) {
        const float span = std::max(resetPx - soft, 1.0f);
        float t = (m - soft) / span;
        t = std::min(std::max(t, 0.0f), 1.0f);
        relax = 1.0f - 0.5f * t;
    }
    st.relax = relax;
    dec.relax = relax;
    dec.extreme = st.extreme;

    const int cooldown = std::max(cfg.cooldownFrames, 1);
    if (st.extreme) {
        // HARD INVARIANT: at most one history drop per `cooldown` frames, no
        // matter how the metric oscillates. An earlier revision also reset
        // "immediately when entering the latch", which let a choppy fast pan
        // (metric alternating above/below the exit threshold) reset every other
        // frame - measured in-engine at 3-frame spacing with cooldown=6. The
        // accumulation between resets is what keeps the image from turning
        // permanently noisy, so the throttle wins over immediacy.
        if (st.framesSinceReset >= cooldown) dec.reset = true;
    }
    (void)wasExtreme;

    if (dec.reset) {
        st.framesSinceReset = 0;
        ++st.resets;
    }
    return dec;
}

char* rtMotionFormatLine(char* buf, int bufLen, const RtMotionEstimate& est,
    const RtMotionDecision& dec) {
    if (!buf || bufLen <= 0) return buf;
    if (est.valid) {
        std::snprintf(buf, (size_t)bufLen,
            "maxPx=%.1f p99Px=%.1f reset=%d", (double)est.maxPx, (double)est.p99Px,
            dec.reset ? 1 : 0);
    } else {
        std::snprintf(buf, (size_t)bufLen, "maxPx=n/a p99Px=n/a reset=%d",
            dec.reset ? 1 : 0);
    }
    return buf;
}

}  // namespace dx12mc
