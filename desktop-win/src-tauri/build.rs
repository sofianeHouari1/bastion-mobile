// Les commandes du pont sont déclarées ici : seules les pages autorisées par capabilities/principal.json peuvent les appeler.
fn main() {
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(tauri_build::AppManifest::new().commands(&[
        "bd_notify",
        "bd_incoming_call",
        "bd_call_ended",
        "bd_call_state",
        "bd_badge",
        "bd_open_external",
        "bd_auto_update",
        "bd_reloaded",
    ])))
    .expect("preparation tauri");
}
