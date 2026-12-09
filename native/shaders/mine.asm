; shader hash: 4c1cf53e034d5651c9232a91f0034cf9
;
; Buffer Definitions:
;
; cbuffer ShaderPackUniforms
; {
;
;   struct hostlayout.ShaderPackUniforms
;   {
;
;       float4 Viewport;                              ; Offset:    0
;       float4 Time;                                  ; Offset:   16
;       float4 CameraPosition;                        ; Offset:   32
;       float4 SunDirection;                          ; Offset:   48
;       float4 PassParams;                            ; Offset:   64
;       float4 Sky;                                   ; Offset:   80
;       float4 SkyColor;                              ; Offset:   96
;       float4 SunsetColor;                           ; Offset:  112
;       float4 Misc;                                  ; Offset:  128
;       column_major float4x4 InvViewProj;            ; Offset:  144
;       column_major float4x4 ViewRotation;           ; Offset:  208
;       float4 Options[4];                            ; Offset:  272
;   
;   } ShaderPackUniforms;                             ; Offset:    0 Size:   336
;
; }
;
;
; Resource Bindings:
;
; Name                                 Type  Format         Dim      ID      HLSL Bind  Count
; ------------------------------ ---------- ------- ----------- ------- -------------- ------
; ShaderPackUniforms                cbuffer      NA          NA     CB0            cb0     1
; DepthTex                          texture     f32          2d      T0             t0     1
; Scene                             texture     i32         ras      T1             t1     1
; OutColor                              UAV     f32          2d      U0             u0     1
;
target datalayout = "e-m:e-p:32:32-i1:32-i8:32-i16:32-i32:32-i64:64-f16:32-f32:32-f64:64-n8:16:32:64"
target triple = "dxil-ms-dx"

%"class.Texture2D<float>" = type { float, %"class.Texture2D<float>::mips_type" }
%"class.Texture2D<float>::mips_type" = type { i32 }
%struct.RaytracingAccelerationStructure = type { i32 }
%"class.RWTexture2D<vector<float, 4> >" = type { <4 x float> }
%hostlayout.ShaderPackUniforms = type { <4 x float>, <4 x float>, <4 x float>, <4 x float>, <4 x float>, <4 x float>, <4 x float>, <4 x float>, <4 x float>, [4 x <4 x float>], [4 x <4 x float>], [4 x <4 x float>] }
%struct.ShadowPayload = type { float }
%dx.types.Handle = type { i8* }
%dx.types.ResRet.f32 = type { float, float, float, float, i32 }
%dx.types.CBufRet.f32 = type { float, float, float, float }
%struct.BuiltInTriangleIntersectionAttributes = type { <2 x float> }

@"\01?DepthTex@@3V?$Texture2D@M@@A" = external constant %"class.Texture2D<float>", align 4
@"\01?Scene@@3URaytracingAccelerationStructure@@A" = external constant %struct.RaytracingAccelerationStructure, align 4
@"\01?OutColor@@3V?$RWTexture2D@V?$vector@M$03@@@@A" = external constant %"class.RWTexture2D<vector<float, 4> >", align 4
@ShaderPackUniforms_legacy = external global %hostlayout.ShaderPackUniforms

; Function Attrs: nounwind
define void @"\01?RayGen@@YAXXZ"() #0 {
  %1 = load %struct.RaytracingAccelerationStructure, %struct.RaytracingAccelerationStructure* @"\01?Scene@@3URaytracingAccelerationStructure@@A", align 4
  %2 = load %"class.RWTexture2D<vector<float, 4> >", %"class.RWTexture2D<vector<float, 4> >"* @"\01?OutColor@@3V?$RWTexture2D@V?$vector@M$03@@@@A", align 4
  %3 = load %hostlayout.ShaderPackUniforms, %hostlayout.ShaderPackUniforms* @ShaderPackUniforms_legacy
  %4 = alloca %struct.ShadowPayload, align 8
  %5 = call %dx.types.Handle @dx.op.createHandleForLib.hostlayout.ShaderPackUniforms(i32 160, %hostlayout.ShaderPackUniforms %3)  ; CreateHandleForLib(Resource)
  %6 = call i32 @dx.op.dispatchRaysIndex.i32(i32 145, i8 0)  ; DispatchRaysIndex(col)
  %7 = call i32 @dx.op.dispatchRaysIndex.i32(i32 145, i8 1)  ; DispatchRaysIndex(col)
  %8 = call i32 @dx.op.dispatchRaysDimensions.i32(i32 146, i8 0)  ; DispatchRaysDimensions(col)
  %9 = call i32 @dx.op.dispatchRaysDimensions.i32(i32 146, i8 1)  ; DispatchRaysDimensions(col)
  %10 = icmp uge i32 %6, %8
  %11 = icmp uge i32 %7, %9
  %12 = or i1 %10, %11
  br i1 %12, label %453, label %13

; <label>:13                                      ; preds = %0
  %14 = load %"class.Texture2D<float>", %"class.Texture2D<float>"* @"\01?DepthTex@@3V?$Texture2D@M@@A", align 4
  %15 = add i32 %8, -1
  %16 = add i32 %9, -1
  %17 = call %dx.types.Handle @"dx.op.createHandleForLib.class.Texture2D<float>"(i32 160, %"class.Texture2D<float>" %14)  ; CreateHandleForLib(Resource)
  %18 = call %dx.types.ResRet.f32 @dx.op.textureLoad.f32(i32 66, %dx.types.Handle %17, i32 0, i32 %6, i32 %7, i32 undef, i32 undef, i32 undef, i32 undef)  ; TextureLoad(srv,mipLevelOrSampleCount,coord0,coord1,coord2,offset0,offset1,offset2)
  %19 = extractvalue %dx.types.ResRet.f32 %18, 0
  %20 = fcmp fast ogt float %19, 0x3EB0C6F7A0000000
  br i1 %20, label %23, label %21

; <label>:21                                      ; preds = %13
  %22 = call %dx.types.Handle @"dx.op.createHandleForLib.class.RWTexture2D<vector<float, 4> >"(i32 160, %"class.RWTexture2D<vector<float, 4> >" %2)  ; CreateHandleForLib(Resource)
  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %22, i32 %6, i32 %7, i32 undef, float 1.000000e+00, float 1.000000e+00, float 1.000000e+00, float 1.000000e+00, i8 15)  ; TextureStore(srv,coord0,coord1,coord2,value0,value1,value2,value3,mask)
  br label %453

; <label>:23                                      ; preds = %13
  %24 = add i32 %6, 1
  %25 = call i32 @dx.op.binary.i32(i32 37, i32 %24, i32 0)  ; IMax(a,b)
  %26 = call i32 @dx.op.binary.i32(i32 37, i32 %7, i32 0)  ; IMax(a,b)
  %27 = call i32 @dx.op.binary.i32(i32 38, i32 %25, i32 %15)  ; IMin(a,b)
  %28 = call i32 @dx.op.binary.i32(i32 38, i32 %26, i32 %16)  ; IMin(a,b)
  %29 = add i32 %6, -1
  %30 = call i32 @dx.op.binary.i32(i32 37, i32 %29, i32 0)  ; IMax(a,b)
  %31 = call i32 @dx.op.binary.i32(i32 38, i32 %30, i32 %15)  ; IMin(a,b)
  %32 = add i32 %7, 1
  %33 = call i32 @dx.op.binary.i32(i32 37, i32 %6, i32 0)  ; IMax(a,b)
  %34 = call i32 @dx.op.binary.i32(i32 37, i32 %32, i32 0)  ; IMax(a,b)
  %35 = call i32 @dx.op.binary.i32(i32 38, i32 %33, i32 %15)  ; IMin(a,b)
  %36 = call i32 @dx.op.binary.i32(i32 38, i32 %34, i32 %16)  ; IMin(a,b)
  %37 = add i32 %7, -1
  %38 = call i32 @dx.op.binary.i32(i32 37, i32 %37, i32 0)  ; IMax(a,b)
  %39 = call i32 @dx.op.binary.i32(i32 38, i32 %38, i32 %16)  ; IMin(a,b)
  %40 = call i32 @dx.op.binary.i32(i32 37, i32 %27, i32 0)  ; IMax(a,b)
  %41 = call i32 @dx.op.binary.i32(i32 37, i32 %28, i32 0)  ; IMax(a,b)
  %42 = call i32 @dx.op.binary.i32(i32 38, i32 %40, i32 %15)  ; IMin(a,b)
  %43 = call i32 @dx.op.binary.i32(i32 38, i32 %41, i32 %16)  ; IMin(a,b)
  %44 = call %dx.types.ResRet.f32 @dx.op.textureLoad.f32(i32 66, %dx.types.Handle %17, i32 0, i32 %42, i32 %43, i32 undef, i32 undef, i32 undef, i32 undef)  ; TextureLoad(srv,mipLevelOrSampleCount,coord0,coord1,coord2,offset0,offset1,offset2)
  %45 = extractvalue %dx.types.ResRet.f32 %44, 0
  %46 = call i32 @dx.op.binary.i32(i32 37, i32 %31, i32 0)  ; IMax(a,b)
  %47 = call i32 @dx.op.binary.i32(i32 38, i32 %46, i32 %15)  ; IMin(a,b)
  %48 = call %dx.types.ResRet.f32 @dx.op.textureLoad.f32(i32 66, %dx.types.Handle %17, i32 0, i32 %47, i32 %43, i32 undef, i32 undef, i32 undef, i32 undef)  ; TextureLoad(srv,mipLevelOrSampleCount,coord0,coord1,coord2,offset0,offset1,offset2)
  %49 = extractvalue %dx.types.ResRet.f32 %48, 0
  %50 = call i32 @dx.op.binary.i32(i32 37, i32 %35, i32 0)  ; IMax(a,b)
  %51 = call i32 @dx.op.binary.i32(i32 37, i32 %36, i32 0)  ; IMax(a,b)
  %52 = call i32 @dx.op.binary.i32(i32 38, i32 %50, i32 %15)  ; IMin(a,b)
  %53 = call i32 @dx.op.binary.i32(i32 38, i32 %51, i32 %16)  ; IMin(a,b)
  %54 = call %dx.types.ResRet.f32 @dx.op.textureLoad.f32(i32 66, %dx.types.Handle %17, i32 0, i32 %52, i32 %53, i32 undef, i32 undef, i32 undef, i32 undef)  ; TextureLoad(srv,mipLevelOrSampleCount,coord0,coord1,coord2,offset0,offset1,offset2)
  %55 = extractvalue %dx.types.ResRet.f32 %54, 0
  %56 = call i32 @dx.op.binary.i32(i32 37, i32 %39, i32 0)  ; IMax(a,b)
  %57 = call i32 @dx.op.binary.i32(i32 38, i32 %56, i32 %16)  ; IMin(a,b)
  %58 = call %dx.types.ResRet.f32 @dx.op.textureLoad.f32(i32 66, %dx.types.Handle %17, i32 0, i32 %52, i32 %57, i32 undef, i32 undef, i32 undef, i32 undef)  ; TextureLoad(srv,mipLevelOrSampleCount,coord0,coord1,coord2,offset0,offset1,offset2)
  %59 = extractvalue %dx.types.ResRet.f32 %58, 0
  %60 = fcmp fast ogt float %45, 0x3EB0C6F7A0000000
  %61 = fcmp fast ogt float %49, 0x3EB0C6F7A0000000
  %62 = and i1 %60, %61
  %63 = fcmp fast ogt float %55, 0x3EB0C6F7A0000000
  %64 = and i1 %62, %63
  %65 = fcmp fast ogt float %59, 0x3EB0C6F7A0000000
  %66 = and i1 %64, %65
  br i1 %66, label %69, label %67

; <label>:67                                      ; preds = %23
  %68 = call %dx.types.Handle @"dx.op.createHandleForLib.class.RWTexture2D<vector<float, 4> >"(i32 160, %"class.RWTexture2D<vector<float, 4> >" %2)  ; CreateHandleForLib(Resource)
  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %68, i32 %6, i32 %7, i32 undef, float 1.000000e+00, float 1.000000e+00, float 1.000000e+00, float 1.000000e+00, i8 15)  ; TextureStore(srv,coord0,coord1,coord2,value0,value1,value2,value3,mask)
  br label %453

; <label>:69                                      ; preds = %23
  %70 = uitofp i32 %8 to float
  %71 = uitofp i32 %9 to float
  %72 = call float @dx.op.binary.f32(i32 35, float %70, float 1.000000e+00)  ; FMax(a,b)
  %73 = call float @dx.op.binary.f32(i32 35, float %71, float 1.000000e+00)  ; FMax(a,b)
  %74 = sitofp i32 %6 to float
  %75 = sitofp i32 %7 to float
  %76 = fadd fast float %74, 5.000000e-01
  %77 = fadd fast float %75, 5.000000e-01
  %78 = fdiv fast float 2.000000e+00, %72
  %79 = fmul fast float %78, %76
  %80 = fdiv fast float 2.000000e+00, %73
  %81 = fmul fast float %80, %77
  %82 = fadd fast float %79, -1.000000e+00
  %83 = fadd fast float %81, -1.000000e+00
  %84 = fsub fast float -0.000000e+00, %83
  %85 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %5, i32 9)  ; CBufferLoadLegacy(handle,regIndex)
  %86 = extractvalue %dx.types.CBufRet.f32 %85, 0
  %87 = extractvalue %dx.types.CBufRet.f32 %85, 1
  %88 = extractvalue %dx.types.CBufRet.f32 %85, 2
  %89 = extractvalue %dx.types.CBufRet.f32 %85, 3
  %90 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %5, i32 10)  ; CBufferLoadLegacy(handle,regIndex)
  %91 = extractvalue %dx.types.CBufRet.f32 %90, 0
  %92 = extractvalue %dx.types.CBufRet.f32 %90, 1
  %93 = extractvalue %dx.types.CBufRet.f32 %90, 2
  %94 = extractvalue %dx.types.CBufRet.f32 %90, 3
  %95 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %5, i32 11)  ; CBufferLoadLegacy(handle,regIndex)
  %96 = extractvalue %dx.types.CBufRet.f32 %95, 0
  %97 = extractvalue %dx.types.CBufRet.f32 %95, 1
  %98 = extractvalue %dx.types.CBufRet.f32 %95, 2
  %99 = extractvalue %dx.types.CBufRet.f32 %95, 3
  %100 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %5, i32 12)  ; CBufferLoadLegacy(handle,regIndex)
  %101 = extractvalue %dx.types.CBufRet.f32 %100, 0
  %102 = extractvalue %dx.types.CBufRet.f32 %100, 1
  %103 = extractvalue %dx.types.CBufRet.f32 %100, 2
  %104 = extractvalue %dx.types.CBufRet.f32 %100, 3
  %105 = fmul fast float %86, %82
  %106 = call float @dx.op.tertiary.f32(i32 46, float %84, float %87, float %105)  ; FMad(a,b,c)
  %107 = call float @dx.op.tertiary.f32(i32 46, float %19, float %88, float %106)  ; FMad(a,b,c)
  %108 = fadd fast float %107, %89
  %109 = fmul fast float %91, %82
  %110 = call float @dx.op.tertiary.f32(i32 46, float %84, float %92, float %109)  ; FMad(a,b,c)
  %111 = call float @dx.op.tertiary.f32(i32 46, float %19, float %93, float %110)  ; FMad(a,b,c)
  %112 = fadd fast float %111, %94
  %113 = fmul fast float %96, %82
  %114 = call float @dx.op.tertiary.f32(i32 46, float %84, float %97, float %113)  ; FMad(a,b,c)
  %115 = call float @dx.op.tertiary.f32(i32 46, float %19, float %98, float %114)  ; FMad(a,b,c)
  %116 = fadd fast float %115, %99
  %117 = fmul fast float %101, %82
  %118 = call float @dx.op.tertiary.f32(i32 46, float %84, float %102, float %117)  ; FMad(a,b,c)
  %119 = call float @dx.op.tertiary.f32(i32 46, float %19, float %103, float %118)  ; FMad(a,b,c)
  %120 = fadd fast float %119, %104
  %121 = call float @dx.op.unary.f32(i32 6, float %120)  ; FAbs(value)
  %122 = call float @dx.op.binary.f32(i32 35, float %121, float 0x3EB0C6F7A0000000)  ; FMax(a,b)
  %123 = fdiv fast float %108, %122
  %124 = fdiv fast float %112, %122
  %125 = fdiv fast float %116, %122
  %126 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %5, i32 2)  ; CBufferLoadLegacy(handle,regIndex)
  %127 = extractvalue %dx.types.CBufRet.f32 %126, 0
  %128 = extractvalue %dx.types.CBufRet.f32 %126, 1
  %129 = extractvalue %dx.types.CBufRet.f32 %126, 2
  %130 = fadd fast float %127, %123
  %131 = fadd fast float %128, %124
  %132 = fadd fast float %129, %125
  %133 = sitofp i32 %27 to float
  %134 = sitofp i32 %28 to float
  %135 = fadd fast float %133, 5.000000e-01
  %136 = fadd fast float %134, 5.000000e-01
  %137 = fmul fast float %78, %135
  %138 = fmul fast float %80, %136
  %139 = fadd fast float %137, -1.000000e+00
  %140 = fadd fast float %138, -1.000000e+00
  %141 = fsub fast float -0.000000e+00, %140
  %142 = fmul fast float %86, %139
  %143 = call float @dx.op.tertiary.f32(i32 46, float %141, float %87, float %142)  ; FMad(a,b,c)
  %144 = call float @dx.op.tertiary.f32(i32 46, float %45, float %88, float %143)  ; FMad(a,b,c)
  %145 = fadd fast float %144, %89
  %146 = fmul fast float %91, %139
  %147 = call float @dx.op.tertiary.f32(i32 46, float %141, float %92, float %146)  ; FMad(a,b,c)
  %148 = call float @dx.op.tertiary.f32(i32 46, float %45, float %93, float %147)  ; FMad(a,b,c)
  %149 = fadd fast float %148, %94
  %150 = fmul fast float %96, %139
  %151 = call float @dx.op.tertiary.f32(i32 46, float %141, float %97, float %150)  ; FMad(a,b,c)
  %152 = call float @dx.op.tertiary.f32(i32 46, float %45, float %98, float %151)  ; FMad(a,b,c)
  %153 = fadd fast float %152, %99
  %154 = fmul fast float %101, %139
  %155 = call float @dx.op.tertiary.f32(i32 46, float %141, float %102, float %154)  ; FMad(a,b,c)
  %156 = call float @dx.op.tertiary.f32(i32 46, float %45, float %103, float %155)  ; FMad(a,b,c)
  %157 = fadd fast float %156, %104
  %158 = call float @dx.op.unary.f32(i32 6, float %157)  ; FAbs(value)
  %159 = call float @dx.op.binary.f32(i32 35, float %158, float 0x3EB0C6F7A0000000)  ; FMax(a,b)
  %160 = fdiv fast float %145, %159
  %161 = fdiv fast float %149, %159
  %162 = fdiv fast float %153, %159
  %163 = sitofp i32 %31 to float
  %164 = fadd fast float %163, 5.000000e-01
  %165 = fmul fast float %78, %164
  %166 = fadd fast float %165, -1.000000e+00
  %167 = fmul fast float %86, %166
  %168 = call float @dx.op.tertiary.f32(i32 46, float %141, float %87, float %167)  ; FMad(a,b,c)
  %169 = call float @dx.op.tertiary.f32(i32 46, float %49, float %88, float %168)  ; FMad(a,b,c)
  %170 = fadd fast float %169, %89
  %171 = fmul fast float %91, %166
  %172 = call float @dx.op.tertiary.f32(i32 46, float %141, float %92, float %171)  ; FMad(a,b,c)
  %173 = call float @dx.op.tertiary.f32(i32 46, float %49, float %93, float %172)  ; FMad(a,b,c)
  %174 = fadd fast float %173, %94
  %175 = fmul fast float %96, %166
  %176 = call float @dx.op.tertiary.f32(i32 46, float %141, float %97, float %175)  ; FMad(a,b,c)
  %177 = call float @dx.op.tertiary.f32(i32 46, float %49, float %98, float %176)  ; FMad(a,b,c)
  %178 = fadd fast float %177, %99
  %179 = fmul fast float %101, %166
  %180 = call float @dx.op.tertiary.f32(i32 46, float %141, float %102, float %179)  ; FMad(a,b,c)
  %181 = call float @dx.op.tertiary.f32(i32 46, float %49, float %103, float %180)  ; FMad(a,b,c)
  %182 = fadd fast float %181, %104
  %183 = call float @dx.op.unary.f32(i32 6, float %182)  ; FAbs(value)
  %184 = call float @dx.op.binary.f32(i32 35, float %183, float 0x3EB0C6F7A0000000)  ; FMax(a,b)
  %185 = fdiv fast float %170, %184
  %186 = fdiv fast float %174, %184
  %187 = fdiv fast float %178, %184
  %188 = sitofp i32 %35 to float
  %189 = sitofp i32 %36 to float
  %190 = fadd fast float %188, 5.000000e-01
  %191 = fadd fast float %189, 5.000000e-01
  %192 = fmul fast float %78, %190
  %193 = fmul fast float %80, %191
  %194 = fadd fast float %192, -1.000000e+00
  %195 = fadd fast float %193, -1.000000e+00
  %196 = fsub fast float -0.000000e+00, %195
  %197 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %5, i32 9)  ; CBufferLoadLegacy(handle,regIndex)
  %198 = extractvalue %dx.types.CBufRet.f32 %197, 0
  %199 = extractvalue %dx.types.CBufRet.f32 %197, 1
  %200 = extractvalue %dx.types.CBufRet.f32 %197, 2
  %201 = extractvalue %dx.types.CBufRet.f32 %197, 3
  %202 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %5, i32 10)  ; CBufferLoadLegacy(handle,regIndex)
  %203 = extractvalue %dx.types.CBufRet.f32 %202, 0
  %204 = extractvalue %dx.types.CBufRet.f32 %202, 1
  %205 = extractvalue %dx.types.CBufRet.f32 %202, 2
  %206 = extractvalue %dx.types.CBufRet.f32 %202, 3
  %207 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %5, i32 11)  ; CBufferLoadLegacy(handle,regIndex)
  %208 = extractvalue %dx.types.CBufRet.f32 %207, 0
  %209 = extractvalue %dx.types.CBufRet.f32 %207, 1
  %210 = extractvalue %dx.types.CBufRet.f32 %207, 2
  %211 = extractvalue %dx.types.CBufRet.f32 %207, 3
  %212 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %5, i32 12)  ; CBufferLoadLegacy(handle,regIndex)
  %213 = extractvalue %dx.types.CBufRet.f32 %212, 0
  %214 = extractvalue %dx.types.CBufRet.f32 %212, 1
  %215 = extractvalue %dx.types.CBufRet.f32 %212, 2
  %216 = extractvalue %dx.types.CBufRet.f32 %212, 3
  %217 = fmul fast float %198, %194
  %218 = call float @dx.op.tertiary.f32(i32 46, float %196, float %199, float %217)  ; FMad(a,b,c)
  %219 = call float @dx.op.tertiary.f32(i32 46, float %55, float %200, float %218)  ; FMad(a,b,c)
  %220 = fadd fast float %219, %201
  %221 = fmul fast float %203, %194
  %222 = call float @dx.op.tertiary.f32(i32 46, float %196, float %204, float %221)  ; FMad(a,b,c)
  %223 = call float @dx.op.tertiary.f32(i32 46, float %55, float %205, float %222)  ; FMad(a,b,c)
  %224 = fadd fast float %223, %206
  %225 = fmul fast float %208, %194
  %226 = call float @dx.op.tertiary.f32(i32 46, float %196, float %209, float %225)  ; FMad(a,b,c)
  %227 = call float @dx.op.tertiary.f32(i32 46, float %55, float %210, float %226)  ; FMad(a,b,c)
  %228 = fadd fast float %227, %211
  %229 = fmul fast float %213, %194
  %230 = call float @dx.op.tertiary.f32(i32 46, float %196, float %214, float %229)  ; FMad(a,b,c)
  %231 = call float @dx.op.tertiary.f32(i32 46, float %55, float %215, float %230)  ; FMad(a,b,c)
  %232 = fadd fast float %231, %216
  %233 = call float @dx.op.unary.f32(i32 6, float %232)  ; FAbs(value)
  %234 = call float @dx.op.binary.f32(i32 35, float %233, float 0x3EB0C6F7A0000000)  ; FMax(a,b)
  %235 = fdiv fast float %220, %234
  %236 = fdiv fast float %224, %234
  %237 = fdiv fast float %228, %234
  %238 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %5, i32 2)  ; CBufferLoadLegacy(handle,regIndex)
  %239 = sitofp i32 %39 to float
  %240 = fadd fast float %239, 5.000000e-01
  %241 = fmul fast float %80, %240
  %242 = fadd fast float %241, -1.000000e+00
  %243 = fsub fast float -0.000000e+00, %242
  %244 = call float @dx.op.tertiary.f32(i32 46, float %243, float %199, float %217)  ; FMad(a,b,c)
  %245 = call float @dx.op.tertiary.f32(i32 46, float %59, float %200, float %244)  ; FMad(a,b,c)
  %246 = fadd fast float %245, %201
  %247 = call float @dx.op.tertiary.f32(i32 46, float %243, float %204, float %221)  ; FMad(a,b,c)
  %248 = call float @dx.op.tertiary.f32(i32 46, float %59, float %205, float %247)  ; FMad(a,b,c)
  %249 = fadd fast float %248, %206
  %250 = call float @dx.op.tertiary.f32(i32 46, float %243, float %209, float %225)  ; FMad(a,b,c)
  %251 = call float @dx.op.tertiary.f32(i32 46, float %59, float %210, float %250)  ; FMad(a,b,c)
  %252 = fadd fast float %251, %211
  %253 = call float @dx.op.tertiary.f32(i32 46, float %243, float %214, float %229)  ; FMad(a,b,c)
  %254 = call float @dx.op.tertiary.f32(i32 46, float %59, float %215, float %253)  ; FMad(a,b,c)
  %255 = fadd fast float %254, %216
  %256 = call float @dx.op.unary.f32(i32 6, float %255)  ; FAbs(value)
  %257 = call float @dx.op.binary.f32(i32 35, float %256, float 0x3EB0C6F7A0000000)  ; FMax(a,b)
  %258 = fdiv fast float %246, %257
  %259 = fdiv fast float %249, %257
  %260 = fdiv fast float %252, %257
  %261 = fsub fast float %160, %185
  %262 = fsub fast float %161, %186
  %263 = fsub fast float %162, %187
  %264 = fsub fast float %235, %258
  %265 = fsub fast float %236, %259
  %266 = fsub fast float %237, %260
  %267 = fmul fast float %265, %263
  %268 = fmul fast float %266, %262
  %269 = fsub fast float %267, %268
  %270 = fmul fast float %266, %261
  %271 = fmul fast float %264, %263
  %272 = fsub fast float %270, %271
  %273 = fmul fast float %264, %262
  %274 = fmul fast float %265, %261
  %275 = fsub fast float %273, %274
  %276 = fmul fast float %269, %269
  %277 = fmul fast float %272, %272
  %278 = fmul fast float %275, %275
  %279 = fadd fast float %277, %278
  %280 = fadd fast float %279, %276
  %281 = call float @dx.op.unary.f32(i32 24, float %280)  ; Sqrt(value)
  %282 = fcmp fast olt float %281, 0x3D71979980000000
  br i1 %282, label %283, label %285

; <label>:283                                     ; preds = %69
  %284 = call %dx.types.Handle @"dx.op.createHandleForLib.class.RWTexture2D<vector<float, 4> >"(i32 160, %"class.RWTexture2D<vector<float, 4> >" %2)  ; CreateHandleForLib(Resource)
  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %284, i32 %6, i32 %7, i32 undef, float 1.000000e+00, float 1.000000e+00, float 1.000000e+00, float 1.000000e+00, i8 15)  ; TextureStore(srv,coord0,coord1,coord2,value0,value1,value2,value3,mask)
  br label %453

; <label>:285                                     ; preds = %69
  %286 = extractvalue %dx.types.CBufRet.f32 %238, 2
  %287 = extractvalue %dx.types.CBufRet.f32 %238, 1
  %288 = extractvalue %dx.types.CBufRet.f32 %238, 0
  %289 = fdiv fast float %269, %281
  %290 = fdiv fast float %272, %281
  %291 = fdiv fast float %275, %281
  %292 = fsub fast float %288, %130
  %293 = fsub fast float %287, %131
  %294 = fsub fast float %286, %132
  %295 = call float @dx.op.dot3.f32(i32 55, float %289, float %290, float %291, float %292, float %293, float %294)  ; Dot3(ax,ay,az,bx,by,bz)
  %296 = fcmp fast olt float %295, 0.000000e+00
  %297 = fsub fast float -0.000000e+00, %289
  %298 = fsub fast float -0.000000e+00, %290
  %299 = fsub fast float -0.000000e+00, %291
  %300 = select i1 %296, float %297, float %289
  %301 = select i1 %296, float %298, float %290
  %302 = select i1 %296, float %299, float %291
  %303 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %5, i32 3)  ; CBufferLoadLegacy(handle,regIndex)
  %304 = extractvalue %dx.types.CBufRet.f32 %303, 0
  %305 = extractvalue %dx.types.CBufRet.f32 %303, 1
  %306 = extractvalue %dx.types.CBufRet.f32 %303, 2
  %307 = fmul fast float %304, %304
  %308 = fmul fast float %305, %305
  %309 = fadd fast float %307, %308
  %310 = fmul fast float %306, %306
  %311 = fadd fast float %309, %310
  %312 = call float @dx.op.unary.f32(i32 24, float %311)  ; Sqrt(value)
  %313 = fcmp fast olt float %312, 0x3EB0C6F7A0000000
  br i1 %313, label %314, label %316

; <label>:314                                     ; preds = %285
  %315 = call %dx.types.Handle @"dx.op.createHandleForLib.class.RWTexture2D<vector<float, 4> >"(i32 160, %"class.RWTexture2D<vector<float, 4> >" %2)  ; CreateHandleForLib(Resource)
  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %315, i32 %6, i32 %7, i32 undef, float 1.000000e+00, float 1.000000e+00, float 1.000000e+00, float 1.000000e+00, i8 15)  ; TextureStore(srv,coord0,coord1,coord2,value0,value1,value2,value3,mask)
  br label %453

; <label>:316                                     ; preds = %285
  %317 = fdiv fast float %304, %312
  %318 = fdiv fast float %305, %312
  %319 = fdiv fast float %306, %312
  %320 = fcmp fast ugt float %318, 0.000000e+00
  br i1 %320, label %323, label %321

; <label>:321                                     ; preds = %316
  %322 = call %dx.types.Handle @"dx.op.createHandleForLib.class.RWTexture2D<vector<float, 4> >"(i32 160, %"class.RWTexture2D<vector<float, 4> >" %2)  ; CreateHandleForLib(Resource)
  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %322, i32 %6, i32 %7, i32 undef, float 1.000000e+00, float 1.000000e+00, float 1.000000e+00, float 1.000000e+00, i8 15)  ; TextureStore(srv,coord0,coord1,coord2,value0,value1,value2,value3,mask)
  br label %453

; <label>:323                                     ; preds = %316
  %324 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %5, i32 4)  ; CBufferLoadLegacy(handle,regIndex)
  %325 = extractvalue %dx.types.CBufRet.f32 %324, 2
  %326 = call float @dx.op.binary.f32(i32 35, float %325, float 0.000000e+00)  ; FMax(a,b)
  %327 = call float @dx.op.dot3.f32(i32 55, float %300, float %301, float %302, float %317, float %318, float %319)  ; Dot3(ax,ay,az,bx,by,bz)
  %328 = call float @dx.op.unary.f32(i32 7, float %327)  ; Saturate(value)
  %329 = fsub fast float 1.000000e+00, %328
  %330 = fmul fast float %329, 0x3FA99999A0000000
  %331 = fadd fast float %330, %326
  %332 = fmul fast float %331, %300
  %333 = fmul fast float %331, %301
  %334 = fmul fast float %331, %302
  %335 = fadd fast float %332, %130
  %336 = fadd fast float %333, %131
  %337 = fadd fast float %334, %132
  %338 = extractvalue %dx.types.CBufRet.f32 %324, 1
  %339 = call float @dx.op.binary.f32(i32 35, float %338, float 1.000000e+00)  ; FMax(a,b)
  %340 = call float @dx.op.unary.f32(i32 6, float %318)  ; FAbs(value)
  %341 = fcmp fast olt float %340, 0x3FEFF7CEE0000000
  %342 = select i1 %341, float 0.000000e+00, float 1.000000e+00
  %343 = select i1 %341, float 1.000000e+00, float 0.000000e+00
  %344 = fmul fast float %343, %319
  %345 = fmul fast float %319, %342
  %346 = fsub fast float -0.000000e+00, %345
  %347 = fmul fast float %342, %318
  %348 = fmul fast float %343, %317
  %349 = fsub fast float %347, %348
  %350 = call float @dx.op.dot3.f32(i32 55, float %344, float %346, float %349, float %344, float %346, float %349)  ; Dot3(ax,ay,az,bx,by,bz)
  %351 = call float @dx.op.unary.f32(i32 25, float %350)  ; Rsqrt(value)
  %352 = fmul fast float %344, %351
  %353 = fmul fast float %351, %346
  %354 = fmul fast float %349, %351
  %355 = fmul fast float %354, %318
  %356 = fmul fast float %353, %319
  %357 = fsub fast float %355, %356
  %358 = fmul fast float %352, %319
  %359 = fmul fast float %354, %317
  %360 = fsub fast float %358, %359
  %361 = fmul fast float %353, %317
  %362 = fmul fast float %352, %318
  %363 = fsub fast float %361, %362
  %364 = mul i32 %6, 1973
  %365 = mul i32 %7, 935066145
  %366 = add i32 %365, -1968809518
  %367 = lshr i32 %366, 28
  %368 = add nuw nsw i32 %367, 4
  %369 = lshr i32 %366, %368
  %370 = xor i32 %369, %366
  %371 = mul i32 %370, 277803737
  %372 = lshr i32 %371, 22
  %373 = xor i32 %372, %371
  %374 = add i32 %373, %364
  %375 = mul i32 %374, 747796405
  %376 = add i32 %375, -1403630843
  %377 = lshr i32 %376, 28
  %378 = add nuw nsw i32 %377, 4
  %379 = lshr i32 %376, %378
  %380 = xor i32 %379, %376
  %381 = mul i32 %380, 277803737
  %382 = lshr i32 %381, 22
  %383 = xor i32 %381, -2048144789
  %384 = xor i32 %383, %382
  %385 = mul i32 %384, 747796405
  %386 = add i32 %385, -1403630843
  %387 = lshr i32 %386, 28
  %388 = add nuw nsw i32 %387, 4
  %389 = lshr i32 %386, %388
  %390 = xor i32 %389, %386
  %391 = mul i32 %390, 277803737
  %392 = lshr i32 %391, 22
  %393 = xor i32 %392, %391
  %394 = lshr i32 %384, 8
  %395 = uitofp i32 %394 to float
  %396 = fmul fast float %395, 0x3E70000000000000
  %397 = lshr i32 %393, 8
  %398 = uitofp i32 %397 to float
  %399 = fmul fast float %398, 0x3E70000000000000
  %400 = call %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32 59, %dx.types.Handle %5, i32 1)  ; CBufferLoadLegacy(handle,regIndex)
  %401 = extractvalue %dx.types.CBufRet.f32 %400, 1
  %402 = call float @dx.op.binary.f32(i32 35, float %401, float 0.000000e+00)  ; FMax(a,b)
  %403 = fptoui float %402 to i32
  %404 = shl i32 %403, 1
  %405 = and i32 %404, 2046
  br label %406

; <label>:406                                     ; preds = %406, %323
  %407 = phi float [ 0.000000e+00, %323 ], [ %447, %406 ]
  %408 = phi i32 [ 0, %323 ], [ %448, %406 ]
  %409 = add nuw nsw i32 %408, %405
  %410 = uitofp i32 %409 to float
  %411 = fmul fast float %410, 0x3FE827F540000000
  %412 = fmul fast float %410, 0x3FE23C21C0000000
  %413 = fadd fast float %411, %396
  %414 = fadd fast float %412, %399
  %415 = call float @dx.op.unary.f32(i32 22, float %413)  ; Frc(value)
  %416 = call float @dx.op.unary.f32(i32 22, float %414)  ; Frc(value)
  %417 = fmul fast float %415, 0x3F36750000000000
  %418 = fadd fast float %417, 0x3FEFFD3160000000
  %419 = fmul fast float %418, %418
  %420 = fsub fast float 1.000000e+00, %419
  %421 = call float @dx.op.binary.f32(i32 35, float 0.000000e+00, float %420)  ; FMax(a,b)
  %422 = call float @dx.op.unary.f32(i32 24, float %421)  ; Sqrt(value)
  %423 = fmul fast float %416, 0x401921FB60000000
  %424 = fmul fast float %418, %317
  %425 = fmul fast float %418, %318
  %426 = fmul fast float %418, %319
  %427 = call float @dx.op.unary.f32(i32 12, float %423)  ; Cos(value)
  %428 = fmul fast float %427, %352
  %429 = fmul fast float %427, %353
  %430 = fmul fast float %427, %354
  %431 = call float @dx.op.unary.f32(i32 13, float %423)  ; Sin(value)
  %432 = fmul fast float %431, %357
  %433 = fmul fast float %431, %360
  %434 = fmul fast float %431, %363
  %435 = fadd fast float %432, %428
  %436 = fadd fast float %433, %429
  %437 = fadd fast float %434, %430
  %438 = fmul fast float %435, %422
  %439 = fmul fast float %436, %422
  %440 = fmul fast float %437, %422
  %441 = fadd fast float %438, %424
  %442 = fadd fast float %439, %425
  %443 = fadd fast float %440, %426
  %444 = call %dx.types.Handle @dx.op.createHandleForLib.struct.RaytracingAccelerationStructure(i32 160, %struct.RaytracingAccelerationStructure %1)  ; CreateHandleForLib(Resource)
  %445 = getelementptr inbounds %struct.ShadowPayload, %struct.ShadowPayload* %4, i32 0, i32 0
  store float 0.000000e+00, float* %445, align 8
  call void @dx.op.traceRay.struct.ShadowPayload(i32 157, %dx.types.Handle %444, i32 13, i32 255, i32 0, i32 0, i32 0, float %335, float %336, float %337, float 0.000000e+00, float %441, float %442, float %443, float %339, %struct.ShadowPayload* nonnull %4)  ; TraceRay(AccelerationStructure,RayFlags,InstanceInclusionMask,RayContributionToHitGroupIndex,MultiplierForGeometryContributionToShaderIndex,MissShaderIndex,Origin_X,Origin_Y,Origin_Z,TMin,Direction_X,Direction_Y,Direction_Z,TMax,payload)
  %446 = load float, float* %445, align 8
  %447 = fadd fast float %446, %407
  %448 = add nuw nsw i32 %408, 1
  %449 = icmp eq i32 %448, 2
  br i1 %449, label %450, label %406, !llvm.loop !30

; <label>:450                                     ; preds = %406
  %451 = fmul fast float %447, 5.000000e-01
  %452 = call %dx.types.Handle @"dx.op.createHandleForLib.class.RWTexture2D<vector<float, 4> >"(i32 160, %"class.RWTexture2D<vector<float, 4> >" %2)  ; CreateHandleForLib(Resource)
  call void @dx.op.textureStore.f32(i32 67, %dx.types.Handle %452, i32 %6, i32 %7, i32 undef, float %451, float %451, float %451, float 1.000000e+00, i8 15)  ; TextureStore(srv,coord0,coord1,coord2,value0,value1,value2,value3,mask)
  br label %453

; <label>:453                                     ; preds = %450, %321, %314, %283, %67, %21, %0
  ret void
}

; Function Attrs: nounwind
define void @"\01?ClosestHit@@YAXUShadowPayload@@UBuiltInTriangleIntersectionAttributes@@@Z"(%struct.ShadowPayload* noalias nocapture %payload, %struct.BuiltInTriangleIntersectionAttributes* nocapture readnone %attr) #0 {
  %1 = getelementptr inbounds %struct.ShadowPayload, %struct.ShadowPayload* %payload, i32 0, i32 0
  store float 0.000000e+00, float* %1, align 4
  ret void
}

; Function Attrs: nounwind
define void @"\01?Miss@@YAXUShadowPayload@@@Z"(%struct.ShadowPayload* noalias nocapture %payload) #0 {
  %1 = getelementptr inbounds %struct.ShadowPayload, %struct.ShadowPayload* %payload, i32 0, i32 0
  store float 1.000000e+00, float* %1, align 4
  ret void
}

; Function Attrs: nounwind readnone
declare i32 @dx.op.dispatchRaysDimensions.i32(i32, i8) #1

; Function Attrs: nounwind readnone
declare i32 @dx.op.dispatchRaysIndex.i32(i32, i8) #1

; Function Attrs: nounwind readnone
declare float @dx.op.binary.f32(i32, float, float) #1

; Function Attrs: nounwind readnone
declare float @dx.op.unary.f32(i32, float) #1

; Function Attrs: nounwind readonly
declare %dx.types.ResRet.f32 @dx.op.textureLoad.f32(i32, %dx.types.Handle, i32, i32, i32, i32, i32, i32, i32) #2

; Function Attrs: nounwind readnone
declare i32 @dx.op.binary.i32(i32, i32, i32) #1

; Function Attrs: nounwind
declare void @dx.op.textureStore.f32(i32, %dx.types.Handle, i32, i32, i32, float, float, float, float, i8) #0

; Function Attrs: nounwind readnone
declare float @dx.op.dot3.f32(i32, float, float, float, float, float, float) #1

; Function Attrs: nounwind readonly
declare %dx.types.CBufRet.f32 @dx.op.cbufferLoadLegacy.f32(i32, %dx.types.Handle, i32) #2

; Function Attrs: nounwind
declare void @dx.op.traceRay.struct.ShadowPayload(i32, %dx.types.Handle, i32, i32, i32, i32, i32, float, float, float, float, float, float, float, float, %struct.ShadowPayload*) #0

; Function Attrs: nounwind readnone
declare float @dx.op.tertiary.f32(i32, float, float, float) #1

; Function Attrs: nounwind readonly
declare %dx.types.Handle @"dx.op.createHandleForLib.class.Texture2D<float>"(i32, %"class.Texture2D<float>") #2

; Function Attrs: nounwind readonly
declare %dx.types.Handle @"dx.op.createHandleForLib.class.RWTexture2D<vector<float, 4> >"(i32, %"class.RWTexture2D<vector<float, 4> >") #2

; Function Attrs: nounwind readonly
declare %dx.types.Handle @dx.op.createHandleForLib.struct.RaytracingAccelerationStructure(i32, %struct.RaytracingAccelerationStructure) #2

; Function Attrs: nounwind readonly
declare %dx.types.Handle @dx.op.createHandleForLib.hostlayout.ShaderPackUniforms(i32, %hostlayout.ShaderPackUniforms) #2

attributes #0 = { nounwind }
attributes #1 = { nounwind readnone }
attributes #2 = { nounwind readonly }

!llvm.ident = !{!0}
!dx.version = !{!1}
!dx.valver = !{!2}
!dx.shaderModel = !{!3}
!dx.resources = !{!4}
!dx.typeAnnotations = !{!14}
!dx.entryPoints = !{!22, !23, !26, !28}

!0 = !{!"dxcoob 1.10.2611.19 (b6a4228f9)"}
!1 = !{i32 1, i32 3}
!2 = !{i32 1, i32 10}
!3 = !{!"lib", i32 6, i32 3}
!4 = !{!5, !10, !12, null}
!5 = !{!6, !8}
!6 = !{i32 0, %"class.Texture2D<float>"* @"\01?DepthTex@@3V?$Texture2D@M@@A", !"DepthTex", i32 0, i32 0, i32 1, i32 2, i32 0, !7}
!7 = !{i32 0, i32 9}
!8 = !{i32 1, %struct.RaytracingAccelerationStructure* @"\01?Scene@@3URaytracingAccelerationStructure@@A", !"Scene", i32 0, i32 1, i32 1, i32 16, i32 0, !9}
!9 = !{i32 0, i32 4}
!10 = !{!11}
!11 = !{i32 0, %"class.RWTexture2D<vector<float, 4> >"* @"\01?OutColor@@3V?$RWTexture2D@V?$vector@M$03@@@@A", !"OutColor", i32 0, i32 0, i32 1, i32 2, i1 false, i1 false, i1 false, !7}
!12 = !{!13}
!13 = !{i32 0, %hostlayout.ShaderPackUniforms* @ShaderPackUniforms_legacy, !"ShaderPackUniforms", i32 0, i32 0, i32 1, i32 336, null}
!14 = !{i32 1, void ()* @"\01?RayGen@@YAXXZ", !15, void (%struct.ShadowPayload*, %struct.BuiltInTriangleIntersectionAttributes*)* @"\01?ClosestHit@@YAXUShadowPayload@@UBuiltInTriangleIntersectionAttributes@@@Z", !18, void (%struct.ShadowPayload*)* @"\01?Miss@@YAXUShadowPayload@@@Z", !21}
!15 = !{!16}
!16 = !{i32 1, !17, !17}
!17 = !{}
!18 = !{!16, !19, !20}
!19 = !{i32 2, !17, !17}
!20 = !{i32 0, !17, !17}
!21 = !{!16, !19}
!22 = !{null, !"", null, !4, null}
!23 = !{void (%struct.ShadowPayload*, %struct.BuiltInTriangleIntersectionAttributes*)* @"\01?ClosestHit@@YAXUShadowPayload@@UBuiltInTriangleIntersectionAttributes@@@Z", !"\01?ClosestHit@@YAXUShadowPayload@@UBuiltInTriangleIntersectionAttributes@@@Z", null, null, !24}
!24 = !{i32 8, i32 10, i32 6, i32 4, i32 7, i32 8, i32 5, !25}
!25 = !{i32 0}
!26 = !{void (%struct.ShadowPayload*)* @"\01?Miss@@YAXUShadowPayload@@@Z", !"\01?Miss@@YAXUShadowPayload@@@Z", null, null, !27}
!27 = !{i32 8, i32 11, i32 6, i32 4, i32 5, !25}
!28 = !{void ()* @"\01?RayGen@@YAXXZ", !"\01?RayGen@@YAXXZ", null, null, !29}
!29 = !{i32 8, i32 7, i32 5, !25}
!30 = distinct !{!30, !31}
!31 = !{!"llvm.loop.unroll.disable"}
