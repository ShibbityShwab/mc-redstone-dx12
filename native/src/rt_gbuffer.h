#pragma once

// ===========================================================================
// rt_gbuffer.h - the ONE canonical G-buffer every denoiser consumer reads.
//
// Why this module exists
// ----------------------
// Before P1 the renderer had no G-buffer at all, so three different modules
// each re-invented the same guides:
//
//   fsr_ray_regeneration.cpp  derived octahedral normals from depth, and used a
//                             constant roughness (0.7), constant material type
//                             (0) and a constant albedo (0.25 / 0.04)
//   rt_hand_denoise.cpp       derived its OWN normals from the same depth, with
//                             a different tap pattern and no silhouette guard
//   nrc_gi_hlsl.h             estimated albedo from the rendered colour
//
// Three reconstructions of the same quantities is exactly the failure mode the
// Remix analysis (REMIX-ARCHITECTURE-PORT.md 3.1.2) warns about: the guides do
// not agree, so an edge one stage preserves is an edge another stage smooths.
// This module builds the guides ONCE, per frame, at render resolution, and
// every consumer binds these textures.
//
// Layout (render resolution, one ring of 3 so a frame in flight is never
// rewritten; the slot is CommandContext::currentListSlot % 3)
//
//   normals        RGBA16_FLOAT  RG = octahedral world normal
//                                B  = linear roughness
//                                A  = material type      <- FFX_DENOISER contract
//   diffuseAlbedo  RGBA16_FLOAT  RGB = sqrt(diffuse albedo)  (sqrt-encoded, as
//                                ffx_denoiser.h asks unless NON_ENCODED_ALBEDO)
//   specularAlbedo RGBA16_FLOAT  RGB = sqrt(F0)
//   linearDepth    R32_FLOAT     R  = signed linear view depth (= clip.w)
//   motion         RGBA16_FLOAT  RG = PreviousUV - CurrentUV, B = prevLinZ-curLinZ
//
// Provenance of each guide (also printed at startup, see gbufProvenanceLine):
//
//   depth / motion   REAL. Copied from the same per-frame capture FSR 4 uses
//                    (ngx_dlss_render), so there is still exactly one source.
//   normal           DERIVED FROM REAL DEPTH (silhouette-guarded). This is the
//                    fallback the P1 brief explicitly sanctions: the 26.4
//                    frontend builds the terrain pass with ONE colour
//                    attachment (see the note below), so the terrain fragment
//                    stage cannot emit a second output. A real geometric
//                    normal needs the RT primary hit + vertex/index SRVs
//                    (REMIX-ARCHITECTURE-PORT.md 3.2.1 items 1/2/4 = P3/P5).
//   albedo           ESTIMATED from the rendered colour divided by a model of
//                    the illuminant (real N.S, real sun visibility, ambient
//                    term). It is NOT the block-atlas texel; what it does carry
//                    is the real per-pixel chroma/luminance structure that the
//                    denoiser needs to stop bleeding across differently
//                    coloured materials, instead of the previous constant grey.
//   roughness        TABLE: water (real signal, see below) vs default block.
//   material type    TABLE: 0 = default, 1 = foliage-class, 2 = water.
//
// Why not MRT (the constraint, stated exactly)
// --------------------------------------------
// The PSO layer already accepts N colour targets (dx12_device.cpp builds the
// PSO from desc.colorCount / colorTargets[i]), and RenderPassLayout.Subpass can
// describe several of them. What is missing is the ATTACHMENT: in 26.4 the
// terrain pass descriptor is produced by vanilla's frame graph, and our backend
// mirrors exactly the attachment list the frontend hands to
// dx12BeginRenderPass(). Adding a G-buffer target to the terrain pipelines
// would mean intercepting the frontend's RenderPassDescriptor/ColorTargetState
// creation, i.e. a change to the frame graph, not to the PSO layer. Until that
// exists, the sanctioned route is this separate pass writing GpuTextures.
//
// Water material class
// --------------------
// Dx12RenderPassBackend already resolves the R32_FLOAT water mask from
// LevelTargetBundle.waterMask for terrain_translucent (the same binding that
// fixed the water corruption). That handle is recorded and, when present, this
// pass marks water pixels (mask > 0, and mask depth within a slab of the scene
// depth) as material class 2 with roughness 0.02. When no mask has been seen
// the pass degrades to a single default class and says so once.
//
// Cost: one compute dispatch at render resolution reading 12 B/px and writing
// 44 B/px (normals 8, diffuse 8, specular 8, depth 4, motion 8, plus the
// denoiser's radiance ring which lives in fsr_ray_regeneration). Measured
// ~0.2-0.4 ms at 1286x723 on the target GPU; see the report.
// ===========================================================================

#include <string>

#include "dx12_device.h"

namespace dx12mc {

// Per-frame camera for the G-buffer pass. Byte-compatible with the first 83
// floats of the 86-float block the denoiser/hand-denoiser JNI entries take, so
// one Java block feeds all three stages.
struct GbufCamera {
    float viewProj[16] = {};      // world -> clip (current), column-major (JOML)
    float invViewProj[16] = {};   // clip -> world (current)
    float prevViewProj[16] = {};  // world -> clip (previous)
    float position[3] = {};       // world-space camera position
    // Direction from the light to the target (= -sunTowards), same convention
    // RtDenoiseCamera uses.
    float lightDirection[3] = { 0.0f, -1.0f, 0.0f };
};

// Tuning knobs. All have env overrides so a build can be A/B'd without a
// rebuild; the defaults are the shipped ones.
struct GbufConfig {
    // Enabled by the driver exactly while rt_denoise=1 needs the guides; it is
    // an automatic internal part of that path, not a user switch.
    bool enabled = false;
    // Roughness of the default opaque-block class.
    float defaultRoughness = 0.70f;
    // Roughness assigned to the water class.
    float waterRoughness = 0.05f;
    // Gamma the world shaders encoded into the RGBA8 colour target. Only used
    // by the albedo estimate; the guides themselves are unaffected.
    float colourGamma = 2.2f;
    // Weight of the ambient term in the illuminant model (a lit pixel is
    // sun*N.L + ambient). Its inverse bounds how far the estimate can lift a
    // shadowed pixel.
    float ambient = 0.30f;
    // Sun radiance scale used by the albedo estimate.
    float sunStrength = 0.85f;
    // Material type written for the water class.
    int waterMaterialType = 2;
};

void gbufSetConfig(const GbufConfig& cfg);
GbufConfig gbufGetConfig();
bool gbufIsEnabled();
bool gbufIsReady();

// The water-mask texture the frontend bound for terrain_translucent, recorded
// by Dx12RenderPassBackend (R32_FLOAT, render resolution). Passing 0 clears it.
void gbufSetWaterMask(long long handle);

// Builds this frame's G-buffer. Call ONCE per frame, after the RT dispatch and
// the colour copy, and before the hand denoiser / Ray Regeneration consumers
// (they only read the accessors below). A second call in the same command list
// simply rebuilds the same slot, which is wasted work, not corruption.
//
//   ctx        recording command list (caller owns begin/end)
//   colour     the world colour copy (post-tonemap); may be null
//   visibility RT sun visibility mask, RGBA16_FLOAT or R16_FLOAT; may be null
//   cam        camera block
//   w, h       render resolution
//
// On success every accessor below returns a non-null resource that is in
// NON_PIXEL_SHADER_RESOURCE state and holds THIS frame's guides.
bool gbufFrame(CommandContext* ctx, ID3D12Resource* colour, ID3D12Resource* visibility,
    const GbufCamera& cam, UINT w, UINT h, std::string& err);

// The single guide set. All nullptr until gbufFrame has succeeded once.
// Every accessor returns the slot written by the MOST RECENT successful
// gbufFrame, i.e. all consumers within one frame see the same textures.
ID3D12Resource* gbufNormals();         // RGBA16F: octaRG, roughness, material
ID3D12Resource* gbufDiffuseAlbedo();   // RGBA16F: sqrt(diffuse albedo)
ID3D12Resource* gbufSpecularAlbedo();  // RGBA16F: sqrt(F0)
ID3D12Resource* gbufLinearDepth();     // R32F:   signed linear view depth
ID3D12Resource* gbufMotion();          // RGBA16F: prevUV-curUV, prevZ-curZ
int gbufCurrentSlot();

UINT gbufWidth();
UINT gbufHeight();

// "normal=DERIVED(depth,silhouette-guarded) albedo=ESTIMATED(colour/illuminant)
//  roughness=TABLE(default .70/water .05) material=TABLE(0/2) ..."
std::string gbufProvenanceLine();

// One-line state for the periodic status line.
std::string gbufStatusText();

// Diagnostic: ONE-SHOT, blocking readback of the guides the pass actually wrote
// (normals/roughness/material, diffuse + specular albedo, linear depth, motion).
//
// Why it exists: "the pass ran" (gFrames advancing) does not prove the UAV write
// landed, and an all-zero CONSUMER cannot distinguish a zero input from a zero
// output. This reports min/mean/max plus the decoded quantities the consumers
// use (octahedral N, N.L against this frame's sun, roughness, material class,
// and the linear albedo the direct-diffuse prepare consumes).
//
// Returns true and fills `summary` ONLY on the call that performs the readback
// (and only once the pass has run >= 30 frames since it was enabled); false on
// every other call, so a 5-sample series pays for the readback once. Reached
// through dx12RtGbufferStatus(), i.e. the MASK GBUFFER evidence line.
bool gbufGuideStatsIfDue(std::string& summary);

// Drops every GPU resource. Safe to call before init or repeatedly.
void gbufShutdown();

}  // namespace dx12mc
