//! Process-wide JNI session and typed resource-handle registry (W3 JNI bridge).
//!
//! The frozen C++ DLL kept one `gCtx` (device, queue, fence, descriptor heaps) and handed Java
//! raw `Dx12Object*` pointers as `jlong` handles with no kind, lifetime or generation check
//! (`native/src/jni_bridge.cpp:13-20`; `renderer/docs/PORTING-MANIFEST-support.md` §3). This
//! module is the Rust replacement for that contract:
//!
//! * one [`Session`] per process, created by the first export that needs it and kept in
//!   [`BRIDGE`] behind a mutex — the manifest's "one `Device` per process" singleton
//!   (`renderer/docs/DEVICE.md` §8);
//! * typed handles: a `jlong` is `(generation << 32) | (slot + 1)`, `0` still means "no object",
//!   and every export validates the slot, the generation and the object kind before using it.
//!   A destroyed handle can never alias a later object in the same slot;
//! * fallible operations return a typed [`BridgeError`] that the JNI layer turns into a Java
//!   `IllegalStateException` (the frozen `throwJava` behaviour); destruction and unmap are
//!   best-effort and never throw, because Java's `close()` paths must stay exception-free.
//!
//! The session owns the W2 [`Device`] (which owns the direct queue and queue fence), the
//! shader-visible CBV/SRV/UAV heap and the sampler heap — exactly the objects the W3 resource
//! subset needs. The RTV/DSV/draw heaps and the command ring belong to the W2 command/pipeline
//! layer (`renderer/docs/RESOURCES.md` §6) and are not created here.
//!
//! Deviations from the oracle are documented in `renderer/docs/JNI-BRIDGE.md`: the JNI
//! `createBuffer` carries no stride, so the bridge declares stride 1 (`BRIDGE_BUFFER_STRIDE`),
//! and an out-of-range texture-view mip request is clamped at the boundary instead of reaching
//! the strict [`TextureView`] constructor.

#![allow(unsafe_code)] // the Send marker for the COM session and the self-test's mapped writes

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use redstone_diag::{Level, counter, diag, evidence};
use redstone_gpu::contracts::{BufferDescription, ContractError};
use redstone_gpu::device::feature_level_text;
use redstone_gpu::{
    Buffer, BufferUsage, CbvSrvUavHeap, DescriptorError, Device, DeviceConfig, GpuError, MapAccess,
    ResourceError, Sampler, SamplerDescription, SamplerHeap, Texture, TextureDescription,
    TextureView,
};

/// The stride a `dx12CreateBuffer` buffer is declared with.
///
/// The frozen ABI's `createBuffer(usage, size)` carries no stride, and the C++ oracle kept the
/// declared size as one byte-array record. `contracts::BufferDescription` requires an explicit
/// stride (`renderer/docs/CONTRACTS.md` §1), so the boundary says "one byte record" explicitly.
/// FFX-facing buffers (W5) must use a stride-carrying path rather than this export; the JNI
/// contract has nowhere to put a record size.
pub(crate) const BRIDGE_BUFFER_STRIDE: u32 = 1;

/// Capability line returned before a device exists (the oracle printed the same zeros from an
/// empty `gCtx`, `native/src/dx12_device.cpp:1448-1460`).
pub(crate) const ZERO_CAPABILITIES: &str =
    "featureLevel=0_0;raytracing=0.0;device5=0;meshShader=none;vrs=0;samplerFeedback=none";

/// Process-wide bridge state. `OnceLock` makes creation race-free; the `Mutex` serializes access
/// because Java calls the render exports from the render thread and the async worker pool.
static BRIDGE: OnceLock<Mutex<Bridge>> = OnceLock::new();

/// A typed JNI-bridge failure.
#[derive(Debug, thiserror::Error)]
pub(crate) enum BridgeError {
    /// No device exists and the operation needs one but may not create it.
    #[error("the D3D12 session is not initialised (dx12CreateDevice has not run)")]
    NotInitialized,
    /// The handle does not address a slot in this process.
    #[error("resource handle 0x{handle:016X} is not registered (never created, or destroyed)")]
    UnknownHandle { handle: u64 },
    /// The slot exists but belongs to a later generation: the handle outlived its object.
    #[error(
        "resource handle 0x{handle:016X} is stale: the object was destroyed and the slot reused"
    )]
    StaleHandle { handle: u64 },
    /// The handle is alive but holds a different object kind.
    #[error("resource handle 0x{handle:016X} is a {actual}, not a {expected}")]
    WrongKind {
        handle: u64,
        expected: &'static str,
        actual: &'static str,
    },
    /// A Java argument cannot be represented.
    #[error("invalid argument: {message}")]
    Argument { message: String },
    /// Device creation or a device-level query failed.
    #[error("dx12 device: {source}")]
    Device {
        #[source]
        source: GpuError,
    },
    /// Resource creation/access failed.
    #[error("{kind}: {source}")]
    Resource {
        kind: &'static str,
        #[source]
        source: ResourceError,
    },
    /// Descriptor-heap creation/view creation failed.
    #[error("{kind}: {source}")]
    Descriptor {
        kind: &'static str,
        #[source]
        source: DescriptorError,
    },
    /// A contract type rejected the request.
    #[error("{kind}: {source}")]
    Contract {
        kind: &'static str,
        #[source]
        source: ContractError,
    },
    /// The device was lost; `report` is the `[dx12-device] DEVICE LOST …` line.
    #[error("device lost: {report}")]
    DeviceLost { report: String },
}

impl BridgeError {
    /// Whether this failure is a destroyed/never-created handle (destructors treat it as benign).
    pub(crate) fn is_handle_noise(&self) -> bool {
        matches!(
            self,
            Self::UnknownHandle { .. } | Self::StaleHandle { .. } | Self::WrongKind { .. }
        )
    }
}

// ---------------------------------------------------------------------------
// Handle table: (generation << 32) | (slot + 1)
// ---------------------------------------------------------------------------

const HANDLE_INDEX_BITS: u32 = 32;
const HANDLE_INDEX_MASK: u64 = u32::MAX as u64;
const FIRST_GENERATION: u32 = 1;

/// Pack a live slot index and its generation into the opaque `jlong` handle.
pub(crate) fn pack_handle(index: u32, generation: u32) -> u64 {
    debug_assert!(generation >= FIRST_GENERATION);
    (u64::from(generation) << HANDLE_INDEX_BITS) | (u64::from(index) + 1)
}

/// Decode a handle into the slot index and generation. `None` for `0` and malformed values.
pub(crate) fn unpack_handle(raw: u64) -> Option<(u32, u32)> {
    let generation = (raw >> HANDLE_INDEX_BITS) as u32;
    let index = (raw & HANDLE_INDEX_MASK) as u32;
    if generation < FIRST_GENERATION || index == 0 {
        return None;
    }
    Some((index - 1, generation))
}

fn next_generation(generation: u32) -> u32 {
    match generation.wrapping_add(1) {
        0 => FIRST_GENERATION,
        next => next,
    }
}

struct Slot<T> {
    generation: u32,
    value: Option<T>,
}

/// The slot registry behind the `jlong` handles.
///
/// It is deliberately not a map from pointer to object: a freed address can be reused by the
/// allocator (the oracle's `RtvDsvKey` incident, `renderer/docs/RESOURCES.md` §7), so a stale
/// handle must fail instead of silently addressing another resource.
pub(crate) struct HandleTable<T> {
    slots: Vec<Slot<T>>,
    free: Vec<u32>,
}

impl<T> Default for HandleTable<T> {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            free: Vec::new(),
        }
    }
}

impl<T> HandleTable<T> {
    /// Register `value` and return its handle. A freed slot is reused with a bumped generation.
    pub(crate) fn insert(&mut self, value: T) -> u64 {
        if let Some(index) = self.free.pop() {
            let slot = &mut self.slots[index as usize];
            slot.value = Some(value);
            pack_handle(index, slot.generation)
        } else {
            let index = self.slots.len() as u32;
            self.slots.push(Slot {
                generation: FIRST_GENERATION,
                value: Some(value),
            });
            pack_handle(index, FIRST_GENERATION)
        }
    }

    fn locate(&self, raw: u64) -> Result<(u32, u32), BridgeError> {
        let Some((index, generation)) = unpack_handle(raw) else {
            return Err(BridgeError::UnknownHandle { handle: raw });
        };
        let Some(slot) = self.slots.get(index as usize) else {
            return Err(BridgeError::UnknownHandle { handle: raw });
        };
        if slot.generation != generation || slot.value.is_none() {
            return Err(BridgeError::StaleHandle { handle: raw });
        }
        Ok((index, generation))
    }

    /// Resolve a live handle.
    pub(crate) fn get(&self, raw: u64) -> Result<&T, BridgeError> {
        let (index, _) = self.locate(raw)?;
        self.slots[index as usize]
            .value
            .as_ref()
            .ok_or(BridgeError::StaleHandle { handle: raw })
    }

    /// Resolve a live handle mutably.
    pub(crate) fn get_mut(&mut self, raw: u64) -> Result<&mut T, BridgeError> {
        let (index, _) = self.locate(raw)?;
        self.slots[index as usize]
            .value
            .as_mut()
            .ok_or(BridgeError::StaleHandle { handle: raw })
    }

    /// Remove and return the object. The handle becomes stale immediately.
    pub(crate) fn take(&mut self, raw: u64) -> Result<T, BridgeError> {
        let (index, _) = self.locate(raw)?;
        let slot = &mut self.slots[index as usize];
        let value = slot
            .value
            .take()
            .ok_or(BridgeError::StaleHandle { handle: raw })?;
        slot.generation = next_generation(slot.generation);
        self.free.push(index);
        Ok(value)
    }

    /// Live object count (test evidence for the free-list reuse).
    #[cfg(test)]
    pub(crate) fn live(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| slot.value.is_some())
            .count()
    }
}

// ---------------------------------------------------------------------------
// Registered objects
// ---------------------------------------------------------------------------

/// One registry entry. The kind is part of the contract: `dx12MapBuffer` on a texture is a bug,
/// not a reinterpretation.
pub(crate) enum Object {
    Texture(Texture),
    Buffer(Buffer),
    Sampler(Sampler),
    TextureView(TextureView),
}

impl Object {
    pub(crate) const fn kind(&self) -> &'static str {
        match self {
            Self::Texture(_) => "texture",
            Self::Buffer(_) => "buffer",
            Self::Sampler(_) => "sampler",
            Self::TextureView(_) => "texture view",
        }
    }
}

// ---------------------------------------------------------------------------
// Session: the W2 device plus the two heaps the resource subset uses
// ---------------------------------------------------------------------------

/// The process's D3D12 device and the descriptor heaps W3 resources live in.
pub(crate) struct Session {
    pub(crate) device: Device,
    pub(crate) srv_heap: CbvSrvUavHeap,
    pub(crate) sampler_heap: SamplerHeap,
}

impl Session {
    /// Create the device and its heaps. The device comes from the same `DeviceConfig::from_env`
    /// path as `device_smoke_test`, so `DX12_DEBUG_LAYER` / `DX12_DEBUG_GPU_VALIDATION` /
    /// `DX12_DRED` keep their meaning.
    fn create() -> Result<Self, BridgeError> {
        let device = Device::create(DeviceConfig::from_env())
            .map_err(|source| BridgeError::Device { source })?;
        let srv_heap =
            CbvSrvUavHeap::create(&device).map_err(|source| BridgeError::Descriptor {
                kind: "create CBV/SRV/UAV heap",
                source,
            })?;
        let sampler_heap =
            SamplerHeap::create(&device).map_err(|source| BridgeError::Descriptor {
                kind: "create sampler heap",
                source,
            })?;
        evidence(format!(
            "[dx12-native] session created: adapter=\"{}\" FL={} queue=direct srv_heap={} \
             slots sampler_heap={} slots",
            device.adapter_info().name,
            feature_level_text(device.caps().feature_level),
            srv_heap.capacity(),
            sampler_heap.capacity()
        ));
        counter!("native.session.created").inc();
        Ok(Self {
            device,
            srv_heap,
            sampler_heap,
        })
    }
}

// ---------------------------------------------------------------------------
// Bridge
// ---------------------------------------------------------------------------

/// The mutable process-wide state every export touches.
#[derive(Default)]
pub(crate) struct Bridge {
    session: Option<Session>,
    objects: HandleTable<Object>,
}

// SAFETY: every access to a `Bridge` (and therefore to its COM interfaces, the mapped buffer
// pointers they own and the handle table) goes through `Mutex<Bridge>`, which is the only owner
// of the value. D3D12 objects are free-threaded for creation, use and release; the one raw
// pointer field (`Buffer::mapped_base`) is only read under that same lock, except for the memory
// a `dx12MapBuffer` returns to Java, whose lifetime the ABI already makes the caller's
// responsibility (`renderer/docs/ABI.md`, ByteBuffer note). The auto-trait is absent only
// because `windows` interfaces wrap a `NonNull`; serializing access restores the guarantee.
unsafe impl Send for Bridge {}

impl Bridge {
    fn ensure_session(&mut self) -> Result<&Session, BridgeError> {
        if self.session.is_none() {
            self.session = Some(Session::create()?);
        }
        self.session.as_ref().ok_or(BridgeError::NotInitialized)
    }

    fn session(&self) -> Result<&Session, BridgeError> {
        self.session.as_ref().ok_or(BridgeError::NotInitialized)
    }

    // -- device queries ----------------------------------------------------

    /// `dx12CreateDevice`: create (or reuse) the session, run the oracle's resource self-test and
    /// return the probe line Java logs.
    fn create_device_probe(&mut self) -> Result<String, BridgeError> {
        let reused = self.session.is_some();
        self.ensure_session()?;
        let self_test = self.resource_self_test()?;
        let session = self.session()?;
        let adapter = session.device.adapter_info().name.clone();
        let feature_level = feature_level_text(session.device.caps().feature_level);
        evidence(format!(
            "[dx12-native] createDevice: adapter=\"{adapter}\" FL={feature_level} session={} \
             self_test=ok",
            if reused { "reused" } else { "created" }
        ));
        Ok(format!(
            "{adapter} (D3D_FEATURE_LEVEL_{feature_level}); {self_test}"
        ))
    }

    /// `dx12GetCapabilities`: the oracle's `deviceCapabilities()` line, zeros before a device.
    fn capabilities(&self) -> String {
        match &self.session {
            Some(session) => session.device.caps().capabilities(),
            None => ZERO_CAPABILITIES.to_owned(),
        }
    }

    /// `dx12GetTimestampFrequency`: 0 until the device exists, like the oracle's `gCtx` field.
    fn timestamp_frequency(&self) -> u64 {
        self.session
            .as_ref()
            .map_or(0, |session| session.device.timestamp_frequency())
    }

    // `dx12GetDeviceHandle` / `dx12GetQueueHandle` are **not** wired: returning the raw COM
    // pointer needs the `windows::core::Interface` trait, which this crate does not depend on.
    // They stay ABI v1 stubs until the W2 surface/FFX handoff adds a raw-handle accessor to
    // `redstone-gpu` (see `renderer/docs/JNI-BRIDGE.md`).
    // -- resource creation -------------------------------------------------

    fn create_texture(
        &mut self,
        usage: i32,
        format: i32,
        width: i32,
        height: i32,
        depth_or_layers: i32,
        mip_levels: i32,
    ) -> Result<u64, BridgeError> {
        self.ensure_session()?;
        let description = TextureDescription::from_java(
            format,
            width,
            height,
            depth_or_layers,
            mip_levels,
            usage,
        )
        .map_err(|source| BridgeError::Resource {
            kind: "create texture",
            source,
        })?;
        let Bridge { session, objects } = self;
        let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let texture = Texture::create(&session.device, &description).map_err(|source| {
            BridgeError::Resource {
                kind: "create texture",
                source,
            }
        })?;
        let handle = objects.insert(Object::Texture(texture));
        if let Ok(Object::Texture(texture)) = objects.get(handle) {
            diag!(
                Level::Debug,
                "[dx12-native] createTexture ok handle=0x{handle:016X} name=\"{}\"",
                texture.debug_name()
            );
        }
        counter!("native.texture.created").inc();
        Ok(handle)
    }

    fn create_buffer(&mut self, usage: i32, size: i64) -> Result<u64, BridgeError> {
        let size = u64::try_from(size).map_err(|_| BridgeError::Argument {
            message: format!("dx12CreateBuffer size must be positive (got {size})"),
        })?;
        if size == 0 {
            return Err(BridgeError::Argument {
                message: "dx12CreateBuffer size must be positive (got 0)".to_owned(),
            });
        }
        self.ensure_session()?;
        let usage = BufferUsage::from_raw(usage.max(0) as u32);
        let description =
            BufferDescription::for_buffer(BRIDGE_BUFFER_STRIDE, size).map_err(|source| {
                BridgeError::Contract {
                    kind: "create buffer",
                    source,
                }
            })?;
        let Bridge { session, objects } = self;
        let session = session.as_ref().ok_or(BridgeError::NotInitialized)?;
        let buffer = Buffer::create(&session.device, usage, description).map_err(|source| {
            BridgeError::Resource {
                kind: "create buffer",
                source,
            }
        })?;
        let handle = objects.insert(Object::Buffer(buffer));
        if let Ok(Object::Buffer(buffer)) = objects.get(handle) {
            diag!(
                Level::Debug,
                "[dx12-native] createBuffer ok handle=0x{handle:016X} name=\"{}\"",
                buffer.debug_name()
            );
        }
        counter!("native.buffer.created").inc();
        Ok(handle)
    }

    fn create_sampler(
        &mut self,
        address_u: i32,
        address_v: i32,
        min_filter: i32,
        mag_filter: i32,
        max_anisotropy: i32,
        max_lod: f32,
    ) -> Result<u64, BridgeError> {
        self.ensure_session()?;
        let description = SamplerDescription::from_java(
            address_u,
            address_v,
            min_filter,
            mag_filter,
            max_anisotropy.max(0) as u32,
            max_lod,
        );
        let Bridge { session, objects } = self;
        let session = session.as_mut().ok_or(BridgeError::NotInitialized)?;
        let Session {
            device,
            sampler_heap,
            ..
        } = session;
        let sampler = sampler_heap
            .create_sampler(device, &description)
            .map_err(|source| BridgeError::Descriptor {
                kind: "create sampler",
                source,
            })?;
        let slot = sampler.slot();
        let handle = objects.insert(Object::Sampler(sampler));
        diag!(
            Level::Debug,
            "[dx12-native] createSampler ok handle=0x{handle:016X} slot={slot}"
        );
        counter!("native.sampler.created").inc();
        Ok(handle)
    }

    fn create_texture_view(
        &mut self,
        texture: u64,
        base_mip: i32,
        mip_levels: i32,
    ) -> Result<u64, BridgeError> {
        self.ensure_session()?;
        let Bridge { session, objects } = self;
        let session = session.as_mut().ok_or(BridgeError::NotInitialized)?;
        let object = objects.get(texture)?;
        let kind = object.kind();
        let Object::Texture(texture) = object else {
            return Err(BridgeError::WrongKind {
                handle: texture,
                expected: "texture",
                actual: kind,
            });
        };
        let (base, levels) = clamp_view_mips(texture.description(), base_mip, mip_levels);
        let Session {
            device, srv_heap, ..
        } = session;
        let view = srv_heap
            .create_texture_srv(device, texture, base, levels)
            .map_err(|source| BridgeError::Descriptor {
                kind: "create texture view",
                source,
            })?;
        let slot = view.slot().index();
        let handle = objects.insert(Object::TextureView(view));
        diag!(
            Level::Debug,
            "[dx12-native] createTextureView ok handle=0x{handle:016X} srv={slot} base_mip={base} \
             mips={levels}"
        );
        counter!("native.texture_view.created").inc();
        Ok(handle)
    }

    // -- resource access ---------------------------------------------------

    fn map_buffer_ptr(
        &mut self,
        handle: u64,
        offset: u64,
        length: u64,
        access: MapAccess,
    ) -> Result<*mut u8, BridgeError> {
        let Bridge { session, objects } = self;
        let object = objects.get_mut(handle)?;
        let kind = object.kind();
        let Object::Buffer(buffer) = object else {
            return Err(BridgeError::WrongKind {
                handle,
                expected: "buffer",
                actual: kind,
            });
        };
        match buffer.map(access, offset, length) {
            Ok(mut range) => {
                let pointer = range.as_mut_slice().as_mut_ptr();
                diag!(
                    Level::Debug,
                    "[dx12-native] mapBuffer ok handle=0x{handle:016X} offset={offset} \
                     length={length} access={access}"
                );
                Ok(pointer)
            }
            Err(error) => {
                // `Buffer` does not own the `Device` (`renderer/docs/DEVICE.md` §5), so a
                // device-lost HRESULT from Map is reported here, at the call site, and the DRED
                // report is appended to the Java error string.
                if error.is_device_lost() {
                    if let (Some(session), Some(hr)) = (session.as_ref(), error.hr()) {
                        let report = session.device.report_device_lost("mapBuffer", hr);
                        return Err(BridgeError::DeviceLost { report });
                    }
                }
                Err(BridgeError::Resource {
                    kind: "map buffer",
                    source: error,
                })
            }
        }
    }

    fn unmap(&mut self, handle: u64) -> Result<(), BridgeError> {
        let object = self.objects.get_mut(handle)?;
        let kind = object.kind();
        let Object::Buffer(buffer) = object else {
            return Err(BridgeError::WrongKind {
                handle,
                expected: "buffer",
                actual: kind,
            });
        };
        buffer.unmap();
        diag!(
            Level::Debug,
            "[dx12-native] unmapBuffer ok handle=0x{handle:016X}"
        );
        Ok(())
    }

    fn destroy(&mut self, handle: u64) -> Result<(), BridgeError> {
        let object = self.objects.take(handle)?;
        match object {
            Object::Texture(texture) => {
                diag!(
                    Level::Debug,
                    "[dx12-native] destroy texture handle=0x{handle:016X} name=\"{}\"",
                    texture.debug_name()
                );
                counter!("native.texture.destroyed").inc();
            }
            Object::Buffer(mut buffer) => {
                buffer.unmap();
                diag!(
                    Level::Debug,
                    "[dx12-native] destroy buffer handle=0x{handle:016X} name=\"{}\"",
                    buffer.debug_name()
                );
                counter!("native.buffer.destroyed").inc();
            }
            Object::Sampler(sampler) => {
                let session = self.session.as_mut().ok_or(BridgeError::NotInitialized)?;
                session.sampler_heap.release(&sampler).map_err(|source| {
                    BridgeError::Descriptor {
                        kind: "release sampler slot",
                        source,
                    }
                })?;
                diag!(
                    Level::Debug,
                    "[dx12-native] destroy sampler handle=0x{handle:016X}"
                );
                counter!("native.sampler.destroyed").inc();
            }
            Object::TextureView(view) => {
                let session = self.session.as_mut().ok_or(BridgeError::NotInitialized)?;
                session
                    .srv_heap
                    .release(&view)
                    .map_err(|source| BridgeError::Descriptor {
                        kind: "release texture-view slot",
                        source,
                    })?;
                diag!(
                    Level::Debug,
                    "[dx12-native] destroy texture view handle=0x{handle:016X}"
                );
                counter!("native.texture_view.destroyed").inc();
            }
        }
        Ok(())
    }

    // -- the oracle's resource self-test ----------------------------------

    /// `runResourceSelfTest` (`native/src/dx12_device.cpp:2001-2044`), using the same JNI paths.
    ///
    /// Creates a texture, a buffer with a write-only map round trip, a sampler and an SRV, then
    /// destroys them in the oracle's order. If a step fails, the objects created before it are
    /// destroyed, so a failed probe does not leak handles. Submits no GPU work.
    fn resource_self_test(&mut self) -> Result<String, BridgeError> {
        let mut created: Vec<u64> = Vec::new();
        let result = self.self_test_steps(&mut created);
        for handle in created.into_iter().rev() {
            if let Err(error) = self.destroy(handle) {
                diag!(
                    Level::Warn,
                    "[dx12-native] self-test cleanup failed handle=0x{handle:016X}: {error}"
                );
            }
        }
        result
    }

    fn self_test_steps(&mut self, created: &mut Vec<u64>) -> Result<String, BridgeError> {
        // 1) texture: RGBA8_UNORM (ordinal 6), 64x64, TEXTURE_BINDING | RENDER_ATTACHMENT.
        let texture = self.create_texture(4 | 8, 6, 64, 64, 1, 1)?;
        created.push(texture);
        // 2) buffer: VERTEX | COPY_DST | MAP_WRITE (32 | 8 | 2), 1024 bytes — UPLOAD heap.
        let buffer = self.create_buffer(32 | 8 | 2, 1024)?;
        created.push(buffer);
        // 3) map write-only, fill, verify through the same mapping (the oracle's exact check;
        // a MAP_READ access would be rejected because usage 42 has no MAP_READ bit).
        let data_ok = {
            let pointer = self.map_buffer_ptr(buffer, 0, 1024, MapAccess::Write)?;
            // SAFETY: `map_buffer_ptr` validated `[0, 1024)` against this buffer's declared size
            // and the buffer is host-visible UPLOAD memory; the mapping stays live until unmap.
            unsafe { std::ptr::write_bytes(pointer, 0x5A, 1024) };
            // SAFETY: same live mapping, same 1024-byte length.
            unsafe { *pointer == 0x5A && *pointer.add(1023) == 0x5A }
        };
        self.unmap(buffer)?;
        // 4) sampler: REPEAT/REPEAT, NEAREST/NEAREST, anisotropy 1, maxLod 16.
        let sampler = self.create_sampler(0, 0, 0, 0, 1, 16.0)?;
        created.push(sampler);
        // 5) SRV over the whole texture (base mip 0, one level).
        let view = self.create_texture_view(texture, 0, 1)?;
        created.push(view);

        let texture_name = {
            let object = self.objects.get(texture)?;
            let kind = object.kind();
            let Object::Texture(texture) = object else {
                return Err(BridgeError::WrongKind {
                    handle: texture,
                    expected: "texture",
                    actual: kind,
                });
            };
            texture.debug_name().to_owned()
        };
        let (buffer_heap, buffer_size, buffer_stride) = {
            let object = self.objects.get(buffer)?;
            match object {
                Object::Buffer(buffer) => (
                    buffer.heap().name(),
                    buffer.size(),
                    buffer.description().stride().get(),
                ),
                other => {
                    return Err(BridgeError::WrongKind {
                        handle: buffer,
                        expected: "buffer",
                        actual: other.kind(),
                    });
                }
            }
        };
        let sampler_slot = match self.objects.get(sampler)? {
            Object::Sampler(sampler) => sampler.slot().to_string(),
            other => {
                return Err(BridgeError::WrongKind {
                    handle: sampler,
                    expected: "sampler",
                    actual: other.kind(),
                });
            }
        };
        let view_slot = match self.objects.get(view)? {
            Object::TextureView(view) => view.slot().index(),
            other => {
                return Err(BridgeError::WrongKind {
                    handle: view,
                    expected: "texture view",
                    actual: other.kind(),
                });
            }
        };

        if !data_ok {
            // The oracle reports a mismatch inside the OK line rather than failing the probe.
            diag!(
                Level::Error,
                "[dx12-native] resource self-test: map write/read MISMATCH on {texture_name}"
            );
            counter!("native.self_test.mismatch").inc();
        }
        let report = format!(
            "SELF-TEST OK (map write/read {}); tex={texture_name}; srv={view_slot} \
             sampler={sampler_slot} buffer(heap={buffer_heap} size={buffer_size} \
             stride={buffer_stride}) gpu_work=0",
            if data_ok { "verified" } else { "MISMATCH" }
        );
        evidence(format!("[dx12-native] {report}"));
        counter!("native.self_test.ok").inc();
        Ok(report)
    }
}

/// Clamp a Java mip range into the texture's chain.
///
/// [`SrvViewDescription::for_texture`](redstone_gpu::resource::SrvViewDescription::for_texture)
/// rejects an out-of-range request, but the ABI boundary must not fail where the C++ build
/// succeeded (the oracle's `std::max(1, mipLevels)` / `std::max(0, baseMipLevel)`,
/// `native/src/dx12_device.cpp:1879-1896`). The clamp keeps the typed API strict for Rust callers
/// and reproduces the oracle's forgiving boundary; the warning fires once per process.
fn clamp_view_mips(description: &TextureDescription, base_mip: i32, mip_levels: i32) -> (u32, u32) {
    let mips = description.mip_levels();
    let requested_base = base_mip.max(0) as u32;
    let requested_levels = mip_levels.max(1) as u32;
    let base = requested_base.min(mips.saturating_sub(1));
    let levels = requested_levels.min(mips - base);
    if base != requested_base || levels != requested_levels {
        static WARNED: AtomicBool = AtomicBool::new(false);
        if !WARNED.swap(true, Ordering::Relaxed) {
            diag!(
                Level::Warn,
                "[dx12-native] createTextureView clamped mip range (base={requested_base} \
                 levels={requested_levels}) to (base={base} levels={levels}) for a {mips}-mip \
                 texture; later clamps are silent"
            );
        }
    }
    (base, levels)
}

// ---------------------------------------------------------------------------
// Global access
// ---------------------------------------------------------------------------

fn bridge() -> &'static Mutex<Bridge> {
    BRIDGE.get_or_init(|| Mutex::new(Bridge::default()))
}

/// Run `f` with exclusive access to the process bridge.
///
/// A panic inside `f` poisons the mutex; diagnostics must survive a panic, so the guard is
/// recovered from the poison exactly like `redstone_diag`'s helper does.
fn with_bridge<T>(f: impl FnOnce(&mut Bridge) -> Result<T, BridgeError>) -> Result<T, BridgeError> {
    let mut guard: MutexGuard<'_, Bridge> = bridge()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    f(&mut guard)
}

/// Decode a `jlong` into the registry's `u64` handle space.
pub(crate) fn as_handle(raw: i64) -> u64 {
    raw as u64
}

// -- free functions consumed by the JNI layer ---------------------------------

/// `dx12CreateDevice`.
pub(crate) fn create_device() -> Result<String, BridgeError> {
    with_bridge(Bridge::create_device_probe)
}

/// `dx12GetCapabilities`.
pub(crate) fn capabilities() -> String {
    match with_bridge(|bridge| Ok(bridge.capabilities())) {
        Ok(line) => line,
        Err(_) => ZERO_CAPABILITIES.to_owned(),
    }
}

/// `dx12GetTimestampFrequency`.
pub(crate) fn timestamp_frequency() -> u64 {
    with_bridge(|bridge| Ok(bridge.timestamp_frequency())).unwrap_or_default()
}

/// `dx12CreateTexture`.
pub(crate) fn create_texture(
    usage: i32,
    format: i32,
    width: i32,
    height: i32,
    depth_or_layers: i32,
    mip_levels: i32,
) -> Result<u64, BridgeError> {
    with_bridge(|bridge| {
        bridge.create_texture(usage, format, width, height, depth_or_layers, mip_levels)
    })
}

/// `dx12CreateBuffer`.
pub(crate) fn create_buffer(usage: i32, size: i64) -> Result<u64, BridgeError> {
    with_bridge(|bridge| bridge.create_buffer(usage, size))
}

/// `dx12CreateSampler`.
pub(crate) fn create_sampler(
    address_u: i32,
    address_v: i32,
    min_filter: i32,
    mag_filter: i32,
    max_anisotropy: i32,
    max_lod: f32,
) -> Result<u64, BridgeError> {
    with_bridge(|bridge| {
        bridge.create_sampler(
            address_u,
            address_v,
            min_filter,
            mag_filter,
            max_anisotropy,
            max_lod,
        )
    })
}

/// `dx12CreateTextureView`.
pub(crate) fn create_texture_view(
    texture: u64,
    base_mip: i32,
    mip_levels: i32,
) -> Result<u64, BridgeError> {
    with_bridge(|bridge| bridge.create_texture_view(texture, base_mip, mip_levels))
}

/// `dx12MapBuffer`: map the range and hand back the mapped pointer plus its length.
///
/// The mapping belongs to the registered `Buffer` and persists until `dx12UnmapBuffer` (or the
/// object's destruction); the caller must not retain the Java `ByteBuffer` past that point
/// (`renderer/docs/ABI.md`).
pub(crate) fn map_buffer(
    handle: u64,
    offset: i64,
    length: i64,
    read: bool,
    write: bool,
) -> Result<(*mut u8, usize), BridgeError> {
    let offset = u64::try_from(offset).map_err(|_| BridgeError::Argument {
        message: format!("dx12MapBuffer offset must not be negative (got {offset})"),
    })?;
    let length = u64::try_from(length).map_err(|_| BridgeError::Argument {
        message: format!("dx12MapBuffer length must not be negative (got {length})"),
    })?;
    let access = match (read, write) {
        (false, true) => MapAccess::Write,
        (true, false) => MapAccess::Read,
        (true, true) => MapAccess::ReadWrite,
        (false, false) => {
            return Err(BridgeError::Argument {
                message: "dx12MapBuffer needs read and/or write; neither was requested".to_owned(),
            });
        }
    };
    let pointer = with_bridge(|bridge| bridge.map_buffer_ptr(handle, offset, length, access))?;
    let length = usize::try_from(length).map_err(|_| BridgeError::Argument {
        message: format!("dx12MapBuffer length {length} does not fit a host usize"),
    })?;
    Ok((pointer, length))
}

/// `dx12UnmapBuffer`. Best-effort: an unknown/stale handle is a warning, never a Java exception
/// (Java's `MappedView.close()` runs on cleanup paths).
pub(crate) fn unmap_buffer(handle: u64) {
    if handle == 0 {
        return;
    }
    if let Err(error) = with_bridge(|bridge| bridge.unmap(handle)) {
        redstone_diag::log(
            Level::Warn,
            format!("[dx12-native] dx12UnmapBuffer ignored: {error}"),
        );
    }
}

/// `dx12DestroyResource`. Best-effort like the oracle's `destroyObject`: a null or stale handle
/// is ignored with a warning, because Java closes resources from cleanup paths that must not
/// throw (and never throw while a command list is open).
pub(crate) fn destroy_resource(handle: u64) {
    if handle == 0 {
        return;
    }
    match with_bridge(|bridge| bridge.destroy(handle)) {
        Ok(()) => {}
        Err(error) if error.is_handle_noise() => redstone_diag::log(
            Level::Warn,
            format!("[dx12-native] dx12DestroyResource ignored: {error}"),
        ),
        Err(error) => redstone_diag::log(
            Level::Error,
            format!("[dx12-native] dx12DestroyResource failed: {error}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use redstone_gpu::GpuFormat;

    fn texture_description(mips: u32) -> TextureDescription {
        TextureDescription::texture_2d(GpuFormat::try_new(6).expect("ordinal 6"), 64, 32)
            .expect("texture description")
            .with_mip_levels(mips)
            .expect("mip levels")
    }

    #[test]
    fn zero_is_never_a_valid_handle() {
        assert_eq!(unpack_handle(0), None);
        let mut table = HandleTable::<u32>::default();
        assert!(matches!(
            table.get(0),
            Err(BridgeError::UnknownHandle { handle: 0 })
        ));
        let handle = table.insert(7);
        assert_ne!(handle, 0);
        assert_eq!(unpack_handle(handle), Some((0, FIRST_GENERATION)));
        assert_eq!(*table.get(handle).expect("live handle"), 7);
    }

    #[test]
    fn destroyed_handle_is_stale_and_slot_reuse_bumps_the_generation() {
        let mut table = HandleTable::<&'static str>::default();
        let first = table.insert("first");
        assert_eq!(table.take(first).expect("take"), "first");
        assert!(matches!(
            table.get(first),
            Err(BridgeError::StaleHandle { .. })
        ));

        let second = table.insert("second");
        assert_eq!(
            unpack_handle(second),
            Some((0, FIRST_GENERATION + 1)),
            "the freed slot is reused with a bumped generation"
        );
        assert!(matches!(
            table.get(first),
            Err(BridgeError::StaleHandle { .. })
        ));
        assert_eq!(*table.get(second).expect("live handle"), "second");
        assert_eq!(table.live(), 1);
        assert_eq!(table.slots.len(), 1, "the free list reuses one slot");
    }

    #[test]
    fn double_take_and_unknown_slots_are_rejected() {
        let mut table = HandleTable::<u32>::default();
        let handle = table.insert(1);
        assert!(table.take(handle).is_ok());
        assert!(matches!(
            table.take(handle),
            Err(BridgeError::StaleHandle { .. })
        ));
        // An index that was never allocated is "unknown", not "stale".
        assert!(matches!(
            table.get(pack_handle(9, FIRST_GENERATION)),
            Err(BridgeError::UnknownHandle { .. })
        ));
        // Generation 0 is malformed.
        assert_eq!(unpack_handle(1), None);
    }

    #[test]
    fn view_mip_requests_are_clamped_into_the_texture_chain() {
        let one_mip = texture_description(1);
        assert_eq!(clamp_view_mips(&one_mip, 0, 1), (0, 1));
        // Negative base / zero levels are the oracle's max(0)/max(1) boundary.
        assert_eq!(clamp_view_mips(&one_mip, -3, 0), (0, 1));
        // A base past the chain clamps to the last mip.
        assert_eq!(clamp_view_mips(&one_mip, 6, 1), (0, 1));

        let three_mips = texture_description(3);
        assert_eq!(clamp_view_mips(&three_mips, 1, 3), (1, 2));
        assert_eq!(clamp_view_mips(&three_mips, 9, 4), (2, 1));
    }

    #[test]
    fn zero_capabilities_line_keeps_the_oracle_field_order() {
        assert_eq!(
            ZERO_CAPABILITIES,
            "featureLevel=0_0;raytracing=0.0;device5=0;meshShader=none;vrs=0;samplerFeedback=none"
        );
    }

    #[test]
    fn a_fresh_bridge_has_no_session_and_reports_the_zero_capability_line() {
        let bridge = Bridge::default();
        assert!(bridge.session.is_none());
        assert_eq!(bridge.capabilities(), ZERO_CAPABILITIES);
        assert_eq!(bridge.timestamp_frequency(), 0);
        assert!(matches!(bridge.session(), Err(BridgeError::NotInitialized)));
    }
}
