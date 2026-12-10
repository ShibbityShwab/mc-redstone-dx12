// rt_motion_harness.cpp - off-box regression test for rt_motion_policy.{h,cpp}.
//
// Compiles the REAL rt_motion_policy.cpp (not a copy) and drives it with
// synthetic camera matrices that use the same convention as the game's motion
// vector capture: row-major storage, row-vector multiply (v' = v * M),
// D3D-style [0,1] depth projection.
//
// It prints one block per camera scenario (still / walk / sprint / fast flick /
// elytra / teleport / 120 fps glide) with the metric, the policy decision and a
// PASS/FAIL verdict, plus analytic cross-checks of the metric:
//   * pure yaw rotation dTheta  -> mv center = tan(dTheta) * f_y
//   * pure lateral move dx at d -> mv        = f_y * dx / d
//
// Build + run: see build-and-run.ps1 in this directory.

#include "../src/rt_motion_policy.h"

#include <cmath>
#include <cstdio>
#include <cstring>
#include <string>
#include <vector>

namespace {

constexpr double kPi = 3.14159265358979323846;

struct M4 {
    float m[16] = {};
};

M4 identityM4() {
    M4 r;
    r.m[0] = r.m[5] = r.m[10] = r.m[15] = 1.0f;
    return r;
}

// Row-vector product: p * (A*B) == (p*A) * B.
M4 mul(const M4& a, const M4& b) {
    M4 c;
    for (int i = 0; i < 4; ++i) {
        for (int j = 0; j < 4; ++j) {
            double s = 0.0;
            for (int k = 0; k < 4; ++k) s += (double)a.m[i * 4 + k] * (double)b.m[k * 4 + j];
            c.m[i * 4 + j] = (float)s;
        }
    }
    return c;
}

// Gauss-Jordan inverse (general 4x4, row-major).
M4 inverse(const M4& in) {
    double a[4][8];
    for (int i = 0; i < 4; ++i) {
        for (int j = 0; j < 4; ++j) a[i][j] = in.m[i * 4 + j];
        for (int j = 0; j < 4; ++j) a[i][4 + j] = (i == j) ? 1.0 : 0.0;
    }
    for (int col = 0; col < 4; ++col) {
        int pivot = col;
        for (int r = col + 1; r < 4; ++r) {
            if (std::fabs(a[r][col]) > std::fabs(a[pivot][col])) pivot = r;
        }
        if (std::fabs(a[pivot][col]) < 1e-12) return identityM4();
        if (pivot != col) {
            for (int j = 0; j < 8; ++j) std::swap(a[col][j], a[pivot][j]);
        }
        const double d = a[col][col];
        for (int j = 0; j < 8; ++j) a[col][j] /= d;
        for (int r = 0; r < 4; ++r) {
            if (r == col) continue;
            const double f = a[r][col];
            if (f == 0.0) continue;
            for (int j = 0; j < 8; ++j) a[r][j] -= f * a[col][j];
        }
    }
    M4 out;
    for (int i = 0; i < 4; ++i) {
        for (int j = 0; j < 4; ++j) out.m[i * 4 + j] = (float)a[i][4 + j];
    }
    return out;
}

void normalize3(float v[3]) {
    const float len = std::sqrt(v[0] * v[0] + v[1] * v[1] + v[2] * v[2]);
    if (len > 1e-9f) {
        v[0] /= len;
        v[1] /= len;
        v[2] /= len;
    }
}

// World -> view, row-vector convention (rows are the camera basis, translation
// in the last row), so p_view = p_world * View and w = view depth.
M4 viewMatrix(float yawDeg, float pitchDeg, const float pos[3], float fwdOut[3]) {
    const double yaw = (double)yawDeg * kPi / 180.0;
    const double pitch = (double)pitchDeg * kPi / 180.0;
    float fwd[3] = { (float)(std::sin(yaw) * std::cos(pitch)), (float)std::sin(pitch),
        (float)(std::cos(yaw) * std::cos(pitch)) };
    normalize3(fwd);
    const float worldUp[3] = { 0.0f, 1.0f, 0.0f };
    float right[3] = { fwd[1] * worldUp[2] - fwd[2] * worldUp[1],
        fwd[2] * worldUp[0] - fwd[0] * worldUp[2],
        fwd[0] * worldUp[1] - fwd[1] * worldUp[0] };
    normalize3(right);
    float up[3] = { right[1] * fwd[2] - right[2] * fwd[1],
        right[2] * fwd[0] - right[0] * fwd[2],
        right[0] * fwd[1] - right[1] * fwd[0] };
    normalize3(up);

    // Row-vector convention: p' = p * V. For flat index k = row*4 + col the
    // accessor is out[j] = sum_i v[i]*m[i*4+j], so the basis vectors go in the
    // COLUMNS of the printed matrix and the translation in its LAST ROW
    // (indices 12..14) - exactly the layout ffx_denoiser.h documents.
    M4 v;
    const float dotR = right[0] * pos[0] + right[1] * pos[1] + right[2] * pos[2];
    const float dotU = up[0] * pos[0] + up[1] * pos[1] + up[2] * pos[2];
    const float dotF = fwd[0] * pos[0] + fwd[1] * pos[1] + fwd[2] * pos[2];
    v.m[0] = right[0];
    v.m[4] = right[1];
    v.m[8] = right[2];
    v.m[12] = -dotR;
    v.m[1] = up[0];
    v.m[5] = up[1];
    v.m[9] = up[2];
    v.m[13] = -dotU;
    v.m[2] = fwd[0];
    v.m[6] = fwd[1];
    v.m[10] = fwd[2];
    v.m[14] = -dotF;
    v.m[3] = 0.0f;
    v.m[7] = 0.0f;
    v.m[11] = 0.0f;
    v.m[15] = 1.0f;
    if (fwdOut) std::memcpy(fwdOut, fwd, sizeof(fwd));
    return v;
}

// View -> clip, row-vector convention, D3D [0,1] depth, w = view z.
M4 projMatrix(float fovYDeg, float aspect, float n, float f) {
    const double t = std::tan((double)fovYDeg * kPi / 180.0 * 0.5);
    const float sy = (float)(1.0 / t);
    const float sx = sy / aspect;
    M4 p;
    p.m[0] = sx;
    p.m[5] = sy;
    p.m[10] = f / (f - n);
    p.m[11] = 1.0f;
    p.m[14] = -f * n / (f - n);
    return p;
}

// Reversed-Z ([0,1] depth with the near plane at 1) - proves the metric does not
// assume which end of the depth range is "near".
M4 projMatrixReversedZ(float fovYDeg, float aspect, float n, float f) {
    const double t = std::tan((double)fovYDeg * kPi / 180.0 * 0.5);
    const float sy = (float)(1.0 / t);
    const float sx = sy / aspect;
    const float A = -n / (f - n);
    const float B = n * f / (f - n);
    M4 p;
    p.m[0] = sx;
    p.m[5] = sy;
    p.m[10] = A;
    p.m[11] = 1.0f;
    p.m[14] = B;
    return p;
}

// OpenGL-style [-1,1] depth. The metric sweeps NDC z over [0,1] only, which in
// this convention covers the far half of the depth range; it must still find a
// usable reference plane and must never produce a false reset.
M4 projMatrixGLDepth(float fovYDeg, float aspect, float n, float f) {
    const double t = std::tan((double)fovYDeg * kPi / 180.0 * 0.5);
    const float sy = (float)(1.0 / t);
    const float sx = sy / aspect;
    M4 p;
    p.m[0] = sx;
    p.m[5] = sy;
    p.m[10] = (f + n) / (f - n);
    p.m[11] = 1.0f;
    p.m[14] = -2.0f * f * n / (f - n);
    return p;
}

// 0 = D3D [0,1], 1 = reversed-Z, 2 = OpenGL [-1,1]
int gProjMode = 0;

struct CameraPath {
    float yawDeg = 0.0f;
    float pitchDeg = 0.0f;
    float pos[3] = { 0.0f, 64.0f, 0.0f };
};

struct FrameSetup {
    M4 vp;
    M4 invVP;
    float pos[3];
    float fwd[3];
};

FrameSetup makeFrame(const CameraPath& cam, float fovY, float aspect, float n, float f) {
    FrameSetup s;
    M4 view = viewMatrix(cam.yawDeg, cam.pitchDeg, cam.pos, s.fwd);
    M4 proj = (gProjMode == 1) ? projMatrixReversedZ(fovY, aspect, n, f)
             : (gProjMode == 2) ? projMatrixGLDepth(fovY, aspect, n, f)
                                : projMatrix(fovY, aspect, n, f);
    s.vp = mul(view, proj);
    s.invVP = inverse(s.vp);
    std::memcpy(s.pos, cam.pos, sizeof(s.pos));
    return s;
}

struct ScenarioResult {
    double maxPx = 0.0;
    double p99Px = 0.0;
    double peakMax = 0.0;
    int resets = 0;
    int frames = 0;
    int framesValid = 0;
    float minRelax = 1.0f;
    dx12mc::RtMotionEstimate last;   // last frame's estimate (diagnostics)
};

struct Scenario {
    std::string name;
    // advance camera from frame index -> camera state
    float fps = 60.0f;
    int frames = 60;
    float speedForward = 0.0f;    // blocks / second along +fwd
    float speedStrafe = 0.0f;     // blocks / second along +right
    float yawRate = 0.0f;         // deg / second
    int burstFrames = -1;         // motion only for the first N frames (<0 = all)
    bool teleportAtEnd = false;
    bool breakMatrices = false;
    // Only integrate motion on even frames: models a choppy pan whose metric
    // oscillates across the exit threshold (the case that used to defeat the
    // cooldown).
    bool alternateMotion = false;
    int projMode = 0;
    int cooldown = 6;
    float resetPx = 64.0f;
    float softPx = 32.0f;
};

ScenarioResult runScenario(const Scenario& sc, float fovY, unsigned W, unsigned H) {
    ScenarioResult out;
    gProjMode = sc.projMode;
    dx12mc::RtMotionPolicyState st;
    dx12mc::RtMotionPolicyConfig cfg;
    cfg.resetPx = sc.resetPx;
    cfg.softPx = sc.softPx;
    cfg.cooldownFrames = sc.cooldown;

    CameraPath cam;
    const float dt = 1.0f / sc.fps;
    FrameSetup prev = makeFrame(cam, fovY, (float)W / (float)H, 0.05f, 512.0f);
    float rightVec[3] = { 1.0f, 0.0f, 0.0f };

    for (int i = 0; i < sc.frames; ++i) {
        bool moving = (sc.burstFrames < 0) || (i < sc.burstFrames);
        if (sc.alternateMotion && (i % 2) == 1) moving = false;
        if (moving) {
            // integrate along the *current* forward / right (same basis recipe
            // as viewMatrix: right = normalize(fwd x worldUp))
            float fwd[3];
            (void)viewMatrix(cam.yawDeg, cam.pitchDeg, cam.pos, fwd);
            float right[3] = { fwd[1] * 0.0f - fwd[2] * 1.0f, fwd[2] * 0.0f - fwd[0] * 0.0f,
                fwd[0] * 1.0f - fwd[1] * 0.0f };
            normalize3(right);
            std::memcpy(rightVec, right, sizeof(right));
            for (int k = 0; k < 3; ++k) {
                cam.pos[k] += fwd[k] * sc.speedForward * dt + right[k] * sc.speedStrafe * dt;
            }
            cam.yawDeg += sc.yawRate * dt;
        }
        if (sc.teleportAtEnd && i == sc.frames - 1) cam.pos[0] += 1000.0f;

        FrameSetup cur = makeFrame(cam, fovY, (float)W / (float)H, 0.05f, 512.0f);
        if (sc.breakMatrices) {
            std::memset(cur.invVP.m, 0, sizeof(cur.invVP.m));
        }

        dx12mc::RtMotionInputs in;
        in.curVP = cur.vp.m;
        in.prevVP = prev.vp.m;
        in.invVP = cur.invVP.m;
        std::memcpy(in.camPos, cur.pos, sizeof(in.camPos));
        in.renderW = W;
        in.renderH = H;

        const dx12mc::RtMotionEstimate est = dx12mc::rtMotionEstimateFromCamera(in);
        const dx12mc::RtMotionDecision dec = dx12mc::rtMotionPolicyUpdate(st, cfg, est);
        out.frames++;
        if (est.valid) {
            out.framesValid++;
            if (est.maxPx > out.peakMax) out.peakMax = est.maxPx;
            out.maxPx += est.maxPx;
            out.p99Px += est.p99Px;
        }
        if (dec.relax < out.minRelax) out.minRelax = dec.relax;
        if (dec.reset) out.resets++;
        out.last = est;
        prev = cur;
    }
    if (out.framesValid > 0) {
        out.maxPx /= out.framesValid;
        out.p99Px /= out.framesValid;
    }
    return out;
}

int gFailures = 0;

void check(bool ok, const std::string& what, const std::string& detail) {
    std::printf("    %-4s %-52s %s\n", ok ? "OK" : "FAIL", what.c_str(), detail.c_str());
    if (!ok) ++gFailures;
}

std::string f2s(const char* fmt, double a, double b = 0.0) {
    char buf[256];
    std::snprintf(buf, sizeof(buf), fmt, a, b);
    return buf;
}

}  // namespace

int main() {
    // Matches the live instance: render_scale=67 @ 1920x1080 -> 1286x723 render,
    // Minecraft default vertical FOV 70 deg, near 0.05, far 512 (render distance).
    const unsigned W = 1286;
    const unsigned H = 723;
    const float fovY = 70.0f;
    const float focalY = (float)((double)H * 0.5 / std::tan((double)fovY * kPi / 180.0 * 0.5));

    std::printf("rt-motion harness: render=%ux%u fovY=%.1fdeg focal=%.2fpx\n", W, H,
        (double)fovY, (double)focalY);
    {
        dx12mc::RtMotionPolicyConfig d;
        std::printf("policy defaults: resetPx=%.0f softPx=%.0f cooldown=%d exit=%.2f\n\n",
            (double)d.resetPx, (double)d.softPx, d.cooldownFrames, (double)d.exitFraction);
    }

    // ---- analytic cross-checks of the metric -----------------------------
    std::printf("[analytic] metric vs closed-form screen-space displacement\n");
    {
        // Pure yaw rotation of 3 deg with no translation. The screen-centre
        // displacement is exactly tan(dTheta) * focalY; the lattice max is
        // larger because tan() grows towards the screen edges (sec^2 factor,
        // up to ~2.5x at |ndc_x| = 0.9) - that is real, edge pixels do move
        // more during a pan and they are the ones that ghost.
        Scenario sc;
        sc.name = "yaw-only 3deg";
        sc.frames = 1;
        sc.yawRate = 180.0f;   // 3 deg per frame at 60 fps
        sc.burstFrames = 1;
        ScenarioResult r = runScenario(sc, fovY, W, H);
        const double expect = std::tan(3.0 * kPi / 180.0) * (double)focalY;
        check(r.maxPx > expect * 0.90 && r.maxPx < expect * 2.60, "yaw 3deg  maxPx ~ tan(3deg)*focal",
            f2s("got %.2f px, centre closed form %.2f px (edge sec^2 factor up to 2.5x)",
                r.maxPx, expect));
    }
    {
        // Pure lateral translation of 0.1 blocks per frame. NDC z depends only
        // on view depth, so every lattice point on the 4-block plane has the
        // same view z and the displacement is exactly focal*dx/4 everywhere.
        Scenario sc;
        sc.name = "strafe 0.1blk";
        sc.frames = 1;
        sc.speedStrafe = 6.0f;      // 0.1 blocks per frame at 60 fps
        sc.burstFrames = 1;
        ScenarioResult r = runScenario(sc, fovY, W, H);
        const double expect = (double)focalY * 0.1 / 4.0;
        std::printf("    [strafe diag] valid=%d samples=%d planes=%d nearest=%.3f\n",
            (int)r.last.valid, r.last.samples, r.last.planes, (double)r.last.nearestPlane);
        check(r.maxPx > expect * 0.93 && r.maxPx < expect * 1.07,
            "strafe 0.1blk/frame maxPx ~ focal*0.1/4",
            f2s("got %.2f px, closed form %.2f px", r.maxPx, expect));
    }

    // ---- policy behaviour per real gameplay scenario ---------------------
    std::printf("\n[scenarios] 60 fps unless noted, render %ux%u\n", W, H);
    struct Case {
        Scenario sc;
        int expectResetsMin;
        int expectResetsMax;
        const char* verdict;
    };
    std::vector<Case> cases;

    {
        Scenario s;
        s.name = "still (60 frames idle)";
        s.frames = 60;
        cases.push_back({ s, 0, 0, "must not reset: accumulation must survive" });
    }
    {
        Scenario s;
        s.name = "walk 4.317 blk/s";
        s.frames = 120;
        s.speedForward = 4.317f;
        cases.push_back({ s, 0, 0, "normal walking must not reset" });
    }
    {
        Scenario s;
        s.name = "sprint 5.612 blk/s";
        s.frames = 120;
        s.speedForward = 5.612f;
        cases.push_back({ s, 0, 0, "sprinting must not reset" });
    }
    {
        Scenario s;
        s.name = "sprint-jump strafe 5.6 blk/s";
        s.frames = 120;
        s.speedForward = 3.9f;
        s.speedStrafe = 4.0f;
        cases.push_back({ s, 0, 1, "diagonal sprint must not reset" });
    }
    {
        Scenario s;
        s.name = "glide 40 blk/s @60fps";
        s.frames = 120;
        s.speedForward = 40.0f;
        cases.push_back({ s, 1, 120 / 6 + 2, "extreme motion resets, throttled by cooldown=6" });
    }
    {
        Scenario s;
        s.name = "glide 70 blk/s @60fps";
        s.frames = 120;
        s.speedForward = 70.0f;
        cases.push_back({ s, 1, 120 / 6 + 2, "max elytra speed resets, throttled" });
    }
    {
        Scenario s;
        s.name = "glide 40 blk/s @120fps";
        s.fps = 120.0f;
        s.frames = 240;
        s.speedForward = 40.0f;
        cases.push_back({ s, 0, 240 / 6 + 2, "half the per-frame displacement at 120fps" });
    }
    {
        Scenario s;
        s.name = "mouse flick 900 deg/s (3 frames)";
        s.frames = 30;
        s.yawRate = 900.0f;
        s.burstFrames = 3;
        cases.push_back({ s, 1, 3, "fast flick resets, then re-accumulates" });
    }
    {
        Scenario s;
        s.name = "choppy fast pan (metric oscillates)";
        s.frames = 120;
        s.yawRate = 900.0f;
        s.alternateMotion = true;
        cases.push_back({ s, 1, 120 / 6 + 1,
            "cooldown must hold even when the metric crosses the exit threshold" });
    }
    {
        Scenario s;
        s.name = "teleport 1000 blocks";
        s.frames = 30;
        s.teleportAtEnd = true;
        cases.push_back({ s, 1, 30, "teleport frame resets" });
    }
    {
        Scenario s;
        s.name = "walk 4.317 blk/s (reversed-Z)";
        s.frames = 120;
        s.speedForward = 4.317f;
        s.projMode = 1;
        cases.push_back({ s, 0, 0, "depth convention must not matter" });
    }
    {
        Scenario s;
        s.name = "glide 40 blk/s (reversed-Z)";
        s.frames = 120;
        s.speedForward = 40.0f;
        s.projMode = 1;
        cases.push_back({ s, 1, 120 / 6 + 2, "still detects extreme motion on reversed-Z" });
    }
    {
        Scenario s;
        s.name = "walk 4.317 blk/s (OpenGL depth)";
        s.frames = 120;
        s.speedForward = 4.317f;
        s.projMode = 2;
        cases.push_back({ s, 0, 0, "depth convention must not matter" });
    }
    {
        Scenario s;
        s.name = "glide 40 blk/s (OpenGL depth)";
        s.frames = 120;
        s.speedForward = 40.0f;
        s.projMode = 2;
        cases.push_back({ s, 1, 120 / 6 + 2, "still detects extreme motion on GL-style depth" });
    }
    {
        Scenario s;
        s.name = "degenerate matrices";
        s.frames = 30;
        s.speedForward = 40.0f;
        s.breakMatrices = true;
        cases.push_back({ s, 0, 0, "unknown metric must never reset" });
    }

    for (const Case& c : cases) {
        const ScenarioResult r = runScenario(c.sc, fovY, W, H);
        std::printf("\n  %s\n", c.sc.name.c_str());
        std::printf("    maxPx(avg)=%.2f peak=%.2f p99(avg)=%.2f resets=%d/%d minRelax=%.2f\n",
            r.maxPx, r.peakMax, r.p99Px, r.resets, r.frames, (double)r.minRelax);
        std::printf("    last: valid=%d samples=%d planes=%d nearestPlane=%.2f\n",
            (int)r.last.valid, r.last.samples, r.last.planes, (double)r.last.nearestPlane);
        std::printf("    policy: %s\n", c.verdict);
        char det[192];
        std::snprintf(det, sizeof(det), "resets=%d in %d frames (allowed %d..%d)", r.resets,
            r.frames, c.expectResetsMin, c.expectResetsMax);
        check(r.resets >= c.expectResetsMin && r.resets <= c.expectResetsMax,
            "reset count in range", det);
        {
            const int cooldown = (c.sc.cooldown >= 1) ? c.sc.cooldown : 6;
            const int maxAllowed = c.sc.frames / cooldown + 1;
            char inv[160];
            std::snprintf(inv, sizeof(inv),
                "resets=%d allowed<=%d (cooldown=%d frames, %d frames total)", r.resets,
                maxAllowed, cooldown, r.frames);
            check(r.resets <= maxAllowed, "hard invariant: <= 1 reset per cooldown", inv);
        }
        if (c.expectResetsMin == 0 && c.expectResetsMax == 0) {
            check(r.maxPx < 64.0, "metric stayed below the 64 px threshold",
                f2s("avg maxPx=%.2f px", r.maxPx));
        }
    }

    // ---- graduated relaxation band ---------------------------------------
    std::printf("\n[graduated] metric between softPx(32) and resetPx(64)\n");
    {
        // Pick a speed that lands in the band: ~30 blocks/s -> ~30px.
        Scenario sc;
        sc.name = "glide 24 blk/s (soft band)";
        sc.frames = 60;
        sc.speedForward = 24.0f;
        sc.softPx = 12.0f;
        sc.resetPx = 64.0f;
        const ScenarioResult r = runScenario(sc, fovY, W, H);
        std::printf("    maxPx(avg)=%.2f minRelax=%.2f resets=%d\n", r.maxPx,
            (double)r.minRelax, r.resets);
        check(r.minRelax < 1.0f && r.minRelax >= 0.5f,
            "relax ramps below 1.0 but never below 0.5",
            f2s("minRelax=%.3f (allowed 0.50..0.99)", r.minRelax));
        check(r.resets == 0, "no hard reset while only relaxing", f2s("resets=%.0f", r.resets));
    }

    // ---- 2026-12-10 RR pop-in fix: p99 outlier resistance + resolution scale
    std::printf("\n[policy] p99 vs single-sample max, resolution-scaled thresholds\n");
    {
        dx12mc::RtMotionPolicyConfig def;
        check(std::fabs(def.resetPx - 160.0f) < 1e-3f,
            "default resetPx is 160 px (720p reference)",
            f2s("resetPx=%.1f", (double)def.resetPx));
        check(std::fabs(def.softPx - 64.0f) < 1e-3f,
            "default softPx is 64 px (720p reference)",
            f2s("softPx=%.1f", (double)def.softPx));

        dx12mc::RtMotionEstimate est;
        est.valid = true;
        est.samples = 273;
        est.planes = 3;

        // A single grazing/corner lattice sample spikes while the frame is
        // otherwise still. maxPx governs would hard-reset; p99 must ignore it.
        dx12mc::RtMotionPolicyState s1;
        est.renderH = 720;
        est.maxPx = 20000.0f;
        est.p99Px = 10.0f;
        const dx12mc::RtMotionDecision d1 = dx12mc::rtMotionPolicyUpdate(s1, def, est);
        {
            char det[192];
            std::snprintf(det, sizeof(det),
                "max=%.0f p99=%.0f -> resets=%d relax=%.2f", (double)est.maxPx,
                (double)est.p99Px, d1.reset ? 1 : 0, (double)d1.relax);
            check(!d1.reset && d1.relax > 0.99f,
                "single-sample max outlier does not reset (p99 governs)", det);
        }

        // Same ~2 deg yaw at 1440p: metric doubles to 72 px, scaled soft is
        // 128 px, so ordinary looking must keep full accumulation.
        dx12mc::RtMotionPolicyState s2;
        est.renderH = 1440;
        est.maxPx = 80.0f;
        est.p99Px = 72.0f;
        const dx12mc::RtMotionDecision d2 = dx12mc::rtMotionPolicyUpdate(s2, def, est);
        {
            char det[192];
            std::snprintf(det, sizeof(det), "p99=%.0f -> resets=%d relax=%.2f",
                (double)est.p99Px, d2.reset ? 1 : 0, (double)d2.relax);
            check(!d2.reset && d2.relax > 0.99f,
                "2 deg yaw at 1440p stays under the doubled soft threshold", det);
        }

        // Fast flick ~8 deg at 1440p (280 px): graduated rejection only.
        dx12mc::RtMotionPolicyState s3;
        est.p99Px = 280.0f;
        est.maxPx = 300.0f;
        const dx12mc::RtMotionDecision d3 = dx12mc::rtMotionPolicyUpdate(s3, def, est);
        {
            char det[192];
            std::snprintf(det, sizeof(det), "p99=%.0f -> resets=%d relax=%.2f",
                (double)est.p99Px, d3.reset ? 1 : 0, (double)d3.relax);
            check(!d3.reset && d3.relax < 1.0f,
                "fast flick at 1440p only relaxes (no hard reset)", det);
        }

        // Violent flick / teleport (860 px at 1440p) must still reset.
        dx12mc::RtMotionPolicyState s4;
        est.p99Px = 860.0f;
        est.maxPx = 900.0f;
        const dx12mc::RtMotionDecision d4 = dx12mc::rtMotionPolicyUpdate(s4, def, est);
        {
            char det[192];
            std::snprintf(det, sizeof(det), "p99=%.0f -> resets=%d",
                (double)est.p99Px, d4.reset ? 1 : 0);
            check(d4.reset, "violent motion at 1440p still resets the history", det);
        }
    }

    std::printf("\n%s (%d failure(s))\n", gFailures == 0 ? "HARNESS PASS" : "HARNESS FAIL",
        gFailures);
    return gFailures == 0 ? 0 : 1;
}
