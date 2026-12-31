// Essai : une simple fenêtre sur Bastion, affichée par le moteur Edge déjà présent dans Windows (WebView2).
// But : vérifier que la caméra s'ouvre là où le moteur Chrome embarqué de l'appli actuelle est refusé.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    tauri::Builder::default()
        .run(tauri::generate_context!())
        .expect("demarrage impossible");
}
