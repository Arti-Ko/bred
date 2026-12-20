use std::time::Duration;

use bred_lib::{app::App, net::Track};

fn workspace(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "bred-voice-{}-{tag}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("каталог");
    dir
}

async fn until(what: &str, limit: Duration, mut ready: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + limit;
    while std::time::Instant::now() < deadline {
        if ready() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("не дождались: {what}");
}

/// Полсекунды «речи»: тон с огибающей, чтобы кодек не схитрил на чистом синусе.
fn speech(ms: usize) -> Vec<f32> {
    let samples = 48 * ms;
    (0..samples)
        .map(|i| {
            let t = i as f32 / 48_000.0;
            0.3 * (0.5 + 0.5 * (t * 4.0 * std::f32::consts::TAU).sin())
                * (t * 220.0 * std::f32::consts::TAU).sin()
        })
        .collect()
}

/// Сколько громкого звука доехало до сведённого выхода.
fn loud_frames(rx: &mut tokio::sync::mpsc::Receiver<Vec<u8>>) -> usize {
    let mut loud = 0;
    while let Ok(frame) = rx.try_recv() {
        let samples: Vec<i16> = frame[bred_lib::audio::OUT_HEADER..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| i16::from_le_bytes(*p))
            .collect();
        let peak = samples.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        if peak > 1000 {
            loud += 1;
        }
    }
    loud
}

/// Говорить в звонок блоками по двадцать миллисекунд, как это делает вебвью.
async fn talk(app: &App, ms: usize) {
    for block in speech(ms).chunks(960) {
        app.audio
            .send_pcm(Track::Audio, block)
            .expect("звук ушёл в кодировщик");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "Запуск через tools/relay-lab.sh с тестовой копией Iroh"]
async fn three_clients_recover_after_repeated_relay_loss() {
    let _ = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .try_init();
    let lab = std::env::var("BRED_RELAY_LAB").expect("tools/relay-lab.sh");
    let path = std::path::Path::new(&lab).join(format!("drop-{}", std::process::id()));
    for key in ["BRED_RELAY_ONLY", "BRED_NO_LAN"] {
        assert!(std::env::var_os(key).is_some());
    }
    let mut apps = vec![];
    let mut sinks = vec![];
    let mut notices = vec![];
    for name in ["one", "two", "three"] {
        let (app, n) = App::start(&workspace(name).join("bred.sqlite"))
            .await
            .unwrap();
        notices.push(n);
        apps.push(app);
    }
    until("relay", Duration::from_secs(45), || {
        apps.iter().all(|a| a.net.relay_now().is_some())
    })
    .await;
    let a = &apps[0];
    let space = a.create_space("Lab").await.unwrap();
    let room = a
        .create_channel(space, "room", "голос", true)
        .await
        .unwrap();
    for b in &apps[1..] {
        let link = a.invite(space).await.unwrap();
        b.join_space(&link).await.unwrap();
        until("room", Duration::from_secs(90), || {
            b.channels(space).unwrap().iter().any(|c| c.id == room)
        })
        .await;
    }
    for b in &apps {
        eprintln!("relay {:?}", b.net.relay_now());
        b.join_call(space, room).await.unwrap();
        let (tx, rx) = tokio::sync::mpsc::channel(512);
        b.audio.set_sink(tx);
        sinks.push(rx);
    }
    let single = path.with_file_name(format!(
        "drop-{}-{}",
        std::process::id(),
        apps[2].net.endpoint_id()
    ));
    let partial = std::env::var_os("LAB_PARTIAL").is_some();
    for round in 0..=if partial { 1 } else { 2 } {
        let path = if partial { &single } else { &path };
        if round > 0 {
            let before = iroh::bred::relay_ping_timeouts();
            std::fs::File::create_new(path).unwrap();
            tokio::time::sleep(Duration::from_secs(40)).await;
            let count = iroh::bred::relay_ping_timeouts() - before;
            let down = apps
                .iter()
                .map(|a| a.net.media().connected().len())
                .collect::<Vec<_>>();
            std::fs::remove_file(path).unwrap();
            eprintln!("round {round} timeouts {count} links {down:?}");
            assert!(count >= 3);
            if partial {
                assert_eq!(down[2], 0);
                assert!(apps[0].net.media().connected().contains(&apps[1].me()));
                assert!(apps[1].net.media().connected().contains(&apps[0].me()));
            } else {
                assert_eq!(down, [0, 0, 0]);
            }
        }
        let start = std::time::Instant::now();
        loop {
            let status = apps
                .iter()
                .map(|a| {
                    assert_eq!(a.net.media().active(), Some((space, room)));
                    (
                        a.net.media().connected().len(),
                        a.net.media().participants().len(),
                        a.net.neighbor_count(),
                    )
                })
                .collect::<Vec<_>>();
            eprintln!("{round} {:?} {status:?}", start.elapsed());
            if status.iter().all(|s| s.0 == 2 && s.1 >= 2) {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(60));
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        for (i, b) in apps.iter().enumerate() {
            for rx in &mut sinks {
                loud_frames(rx);
            }
            talk(b, 1500).await;
            tokio::time::sleep(Duration::from_millis(800)).await;
            for (j, rx) in sinks.iter_mut().enumerate() {
                if i != j {
                    let n = loud_frames(rx);
                    eprintln!("{i}->{j}: {n}");
                    assert!(n > 30);
                }
            }
        }
    }
    for app in apps {
        app.net.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn invite_limits_and_retries() {
    use bred_lib::app::InviteOptions;
    let (host, _h) = App::start(&workspace("host").join("bred.sqlite"))
        .await
        .unwrap();
    let (guest, _g) = App::start(&workspace("guest").join("bred.sqlite"))
        .await
        .unwrap();
    let (other, _o) = App::start(&workspace("other").join("bred.sqlite"))
        .await
        .unwrap();
    let space = host.create_space("Invite checks").await.unwrap();
    assert!(guest.join_space("broken").await.is_err());
    let revoked = host.invite(space).await.unwrap();
    let id = host.invites(space).unwrap()[0].id;
    host.revoke_invite(space, id).await.unwrap();
    assert!(guest
        .join_space(&revoked)
        .await
        .unwrap_err()
        .to_string()
        .contains("погашено"));
    let expired = host
        .invite_with(
            space,
            InviteOptions {
                expires_in: 1,
                uses: 0,
            },
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(guest
        .join_space(&expired)
        .await
        .unwrap_err()
        .to_string()
        .contains("истёк"));
    let single = host
        .invite_with(
            space,
            InviteOptions {
                expires_in: 0,
                uses: 1,
            },
        )
        .await
        .unwrap();
    assert_eq!(guest.join_space(&single).await.unwrap(), space);
    assert_eq!(guest.join_space(&single).await.unwrap(), space);
    assert!(other
        .join_space(&single)
        .await
        .unwrap_err()
        .to_string()
        .contains("уже вошли"));
    assert_eq!(
        host.invites(space)
            .unwrap()
            .iter()
            .find(|i| i.uses == 1)
            .unwrap()
            .used,
        1
    );
    for app in [guest, other, host] {
        app.net.shutdown().await;
    }
}
