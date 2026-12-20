#!/bin/bash
# Run against a local Iroh HTTP relay, or omit LAB_RELAY for the public pool.
set -eu
cd "$(dirname "$0")/../src-tauri"
BRED_RELAY_LAB="$(mktemp -d)"
export BRED_RELAY_LAB
export BRED_NO_LAN=1 BRED_RELAY_ONLY=1
cp -R vendor/iroh "$BRED_RELAY_LAB/iroh"
cd "$BRED_RELAY_LAB/iroh"
# Inject loss before the receive path can reset the idle timer.
perl -i -pe '
    if (/^struct ActiveRelayActor \{/) { $_ .= "    lab_id: String,\n"; }
    if (/let relay_client_builder = Self::create_relay_builder/) {
        $_ = "        let lab_id = connection_opts.secret_key.public().to_string();\n" . $_;
    }
    if (/^        ActiveRelayActor \{/) { $_ .= "            lab_id,\n"; }
    if (/msg = client_stream.next\(\) => \{/) {
        $_ .= q{
                    let base = std::path::Path::new(env!("BRED_RELAY_LAB"));
                    let pid = std::process::id();
                    if matches!(msg, Some(Ok(_))) &&
                        (base.join(format!("drop-{pid}")).exists() ||
                         base.join(format!("drop-{pid}-{}", self.lab_id)).exists()) {
                        continue;
                    }
        } . "\n";
    }
' src/socket/transports/relay/actor.rs
perl -i -pe 'if (/^pub fn default_relay_mode\(\) -> RelayMode/) { $_ .= q{    if let Ok(url) = std::env::var("LAB_RELAY") { return RelayMode::Custom(url.parse::<RelayUrl>().unwrap().into()); }} . "\n"; }' src/endpoint.rs
cd - >/dev/null
cargo --config "patch.crates-io.iroh.path=\"$BRED_RELAY_LAB/iroh\"" test --locked --test relay_lab -- --ignored --nocapture
