//! `dx12_mc.dll` entrypoint — the only place where JNI exports live.
//!
//! Every export uses `EnvUnowned::with_env`, which catches panics before they cross the JNI
//! boundary (unwinding into the JVM aborts the process). The full export set is generated from the
//! ABI manifest in W0; this scaffold exports the device-probe symbol so the DLL can be smoke-loaded
//! by the client.

use jni::errors::{Result as JniResult, ThrowRuntimeExAndDefault};
use jni::objects::JClass;
use jni::sys::jstring;
use jni::EnvUnowned;

const SCAFFOLD_MESSAGE: &str =
    "Redstone Render native (Rust scaffold): renderer not wired yet";

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_xgdt_dx12_dx12_Dx12Native_dx12CreateDevice(
    mut env: EnvUnowned<'_>,
    _class: JClass<'_>,
) -> jstring {
    env.with_env(|env| -> JniResult<jstring> {
        let java_string = env.new_string(SCAFFOLD_MESSAGE)?;
        Ok(java_string.into_raw())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}
