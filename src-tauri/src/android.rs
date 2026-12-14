//! Android запускает этот код до создания WebView и сетевого узла.
use jni::{errors::ThrowRuntimeExAndDefault, objects::JObject, EnvUnowned};
use std::sync::Once;

#[no_mangle]
pub extern "system" fn Java_dev_bred_app_MainActivity_initNetwork<'local>(
    mut env: EnvUnowned<'local>,
    _activity: JObject<'local>,
    application: JObject<'local>,
) {
    static INIT: Once = Once::new();
    env.with_env(|env| -> jni::errors::Result<()> {
        let vm = env.get_java_vm()?;
        let context = env.new_global_ref(&application)?;
        rustls_platform_verifier::android::init_with_env(env, application)?;
        INIT.call_once(|| {
            // SAFETY: VM живёт до выхода процесса. Храним глобальную ссылку
            // на Application (не Activity) столько же, сколько работает DNS.
            let context = Box::leak(Box::new(context));
            unsafe {
                iroh::dns::install_android_jni_context(
                    vm.get_raw().cast(),
                    context.as_obj().as_raw().cast(),
                );
            }
        });
        Ok(())
    })
    .resolve::<ThrowRuntimeExAndDefault>()
}
