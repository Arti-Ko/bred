//! Звук ядра на настоящих устройствах: микрофон доходит до кодировщика,
//! колонки получают сведение. Нужны микрофон и колонки — поэтому `ignore`.

use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use bred_lib::audio::{device::NativeAudio, AudioEngine};

#[test]
#[ignore = "нужны микрофон и колонки"]
fn microphone_reaches_the_encoder_through_the_core() {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let engine = AudioEngine::new(tx);
    let sent = Arc::new(AtomicUsize::new(0));
    let counter = sent.clone();
    engine.set_send(Arc::new(move |_, _, _, _| {
        counter.fetch_add(1, Ordering::Relaxed);
    }));
    let levels = Arc::new(AtomicUsize::new(0));
    let heard = levels.clone();

    let native = NativeAudio::default();
    native
        .start(
            &engine,
            Arc::new(move |_| {
                heard.fetch_add(1, Ordering::Relaxed);
            }),
            None,
            None,
        )
        .expect("микрофон и колонки открылись");
    std::thread::sleep(Duration::from_millis(1500));
    native.stop();

    let frames = sent.load(Ordering::Relaxed);
    // Полторы секунды — 75 кадров по 20 мс; запас на разгон устройств.
    assert!(frames >= 50, "до кодировщика дошло {frames} кадров");
    assert!(
        levels.load(Ordering::Relaxed) >= 10,
        "уровень микрофона не приходил"
    );
}
