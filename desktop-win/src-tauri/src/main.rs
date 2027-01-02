// Appli de bureau Windows : une fenêtre sur l'espace de la structure, affichée par le moteur Edge déjà présent dans
// Windows (WebView2). Elle reste active dans la zone de notification (à côté de l'horloge) quand on la ferme, pour
// recevoir les appels et les messages. Aucun pistage, aucun service tiers.
//
// Pourquoi ce moteur : l'ancienne appli embarquait le moteur Chrome, à qui Windows refusait la caméra sur certains PC
// (mesuré sur un Samsung Galaxy Book : Chrome et l'ancienne appli refusés, Edge accepté).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod brand;

use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tauri::image::Image;
use tauri::menu::{CheckMenuItemBuilder, MenuBuilder, MenuItemBuilder};
use tauri::webview::DownloadEvent;
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, State, Url, UserAttentionType, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_notification::NotificationExt as _;
use tauri_plugin_opener::OpenerExt as _;

/// État de l'appli : fermeture demandée, appel en cours, mise à jour téléchargée (numéro, fichier).
struct St {
    quitting: AtomicBool,
    call_on: AtomicBool,
    busy: AtomicBool,
    ready: Mutex<Option<(u64, PathBuf)>>,
    /// « Recharger » vient d'être demandé : jusqu'à cette heure (secondes), une mise à jour prête est installée tout de suite.
    now_until: AtomicI64,
}

/// Adresse de la structure : son espace, sa connexion (auth.) et sa visio (meet.).
fn ours(u: &str) -> bool {
    match Url::parse(u) {
        Ok(x) => {
            let h = x.host_str().unwrap_or("");
            x.scheme() == "https" && (h == brand::BASE || h.ends_with(&format!(".{}", brand::BASE)))
        }
        Err(_) => false,
    }
}

fn data_dir(app: &AppHandle) -> PathBuf {
    let d = app.path().app_data_dir().unwrap_or_else(|_| std::env::temp_dir().join("bastion-bureau"));
    let _ = fs::create_dir_all(&d);
    d
}

/// Journal de l'appli (fichier texte dans son dossier de données) : ce que la page a demandé et ce que Windows a répondu.
/// Sert au diagnostic ; il ne contient ni message ni nom de correspondant.
fn log(app: &AppHandle, line: &str) {
    use std::io::Write;
    let p = data_dir(app).join("journal.txt");
    if fs::metadata(&p).map(|m| m.len() > 200_000).unwrap_or(false) {
        let _ = fs::remove_file(&p);
    }
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(f, "{} {}", t, line);
    }
}

/// Affiche une notification Windows et note le résultat dans le journal.
fn toast(app: &AppHandle, what: &str, title: &str, body: &str) {
    let r = app.notification().builder().title(title).body(body).show();
    log(app, &format!("notification {} : {}", what, match &r { Ok(_) => "envoyee a Windows".to_string(), Err(e) => format!("ERREUR {}", e) }));
}

/// Dit à la page si la fenêtre est masquée (fermée avec la croix ou réduite). Sans cela, le moteur Edge la croit
/// toujours affichée : une discussion restée ouverte avalait les nouveaux messages (ni compteur ni notification).
fn masque(w: &tauri::WebviewWindow, m: bool) {
    let _ = w.eval(&format!("window.__bdVis && window.__bdVis({})", m));
}

fn show(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

fn hidden_now(app: &AppHandle) -> bool {
    app.get_webview_window("main").map(|w| !w.is_visible().unwrap_or(true)).unwrap_or(true)
}

// ---------- Pont appelé par la page (window.bastionDesktop) ----------

#[tauri::command]
fn bd_notify(app: AppHandle, title: String, body: String) {
    if let Some(w) = app.get_webview_window("main") {
        let (v, f) = (w.is_visible().unwrap_or(false), w.is_focused().unwrap_or(false));
        if v && f {
            log(&app, "message : fenetre ouverte au premier plan, pas de notification");
            return;
        }
        log(&app, &format!("message : fenetre visible={} premier plan={}", v, f));
    }
    let t = if title.trim().is_empty() { brand::NAME.to_string() } else { title };
    toast(&app, "de message", &t, &body);
}

#[tauri::command]
fn bd_incoming_call(app: AppHandle, st: State<'_, St>, name: String) {
    st.call_on.store(true, Ordering::SeqCst);
    show(&app);
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.set_always_on_top(true);
        let _ = w.request_user_attention(Some(UserAttentionType::Critical));
        let w2 = w.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            let _ = w2.set_always_on_top(false);
        });
    }
    toast(&app, "d'appel", "Appel entrant", &name);
}

#[tauri::command]
fn bd_call_ended(app: AppHandle, st: State<'_, St>) {
    st.call_on.store(false, Ordering::SeqCst);
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.request_user_attention(None);
    }
}

#[tauri::command]
fn bd_call_state(st: State<'_, St>, on: bool) {
    st.call_on.store(on, Ordering::SeqCst);
}

/// Dernier nombre de messages non lus affiché sur l'icône.
static LAST_BADGE: AtomicI64 = AtomicI64::new(-1);

/// Dessine une pastille rouge avec le nombre de messages non lus (chiffre de 1 à 9, « + » au-delà) dans une image RVBA.
fn pastille(buf: &mut [u8], w: i32, h: i32, cx: i32, cy: i32, r: i32, n: i64) {
    let mut px = |x: i32, y: i32, c: [u8; 4]| {
        if x >= 0 && y >= 0 && x < w && y < h {
            let i = ((y * w + x) * 4) as usize;
            if i + 4 <= buf.len() {
                buf[i..i + 4].copy_from_slice(&c);
            }
        }
    };
    for y in (cy - r)..=(cy + r) {
        for x in (cx - r)..=(cx + r) {
            let (dx, dy) = (x - cx, y - cy);
            if dx * dx + dy * dy <= r * r {
                px(x, y, [226, 45, 45, 255]);
            }
        }
    }
    const G: [[u8; 5]; 11] = [
        [0b111, 0b101, 0b101, 0b101, 0b111],
        [0b010, 0b110, 0b010, 0b010, 0b111],
        [0b111, 0b001, 0b111, 0b100, 0b111],
        [0b111, 0b001, 0b111, 0b001, 0b111],
        [0b101, 0b101, 0b111, 0b001, 0b001],
        [0b111, 0b100, 0b111, 0b001, 0b111],
        [0b111, 0b100, 0b111, 0b101, 0b111],
        [0b111, 0b001, 0b010, 0b010, 0b010],
        [0b111, 0b101, 0b111, 0b101, 0b111],
        [0b111, 0b101, 0b111, 0b001, 0b111],
        [0b000, 0b010, 0b111, 0b010, 0b000],
    ];
    let g = G[if n > 9 { 10 } else { n.max(0) as usize }];
    let s = std::cmp::max(1, (r * 2) / 9);
    let (gx, gy) = (cx - (3 * s) / 2, cy - (5 * s) / 2);
    for (row, bits) in g.iter().enumerate() {
        for col in 0..3i32 {
            if (bits >> (2 - col)) & 1 == 1 {
                for yy in 0..s {
                    for xx in 0..s {
                        px(gx + col * s + xx, gy + (row as i32) * s + yy, [255, 255, 255, 255]);
                    }
                }
            }
        }
    }
}

/// Messages non lus : pastille rouge sur l'icône près de l'horloge et sur celle de la barre des tâches, nombre dans le
/// titre et dans l'info-bulle ; la barre des tâches clignote quand un nouveau message arrive hors premier plan.
#[tauri::command]
fn bd_badge(app: AppHandle, n: i64) {
    let n = n.max(0);
    let prev = LAST_BADGE.swap(n, Ordering::SeqCst);
    if prev == n {
        return;
    }
    log(&app, &format!("pastille : {} non lu(s)", n));
    let label = if n > 0 { format!("{} — {} non lu{}", brand::NAME, n, if n > 1 { "s" } else { "" }) } else { brand::NAME.to_string() };
    if let Some(t) = app.tray_by_id("tray") {
        let _ = t.set_tooltip(Some(label.as_str()));
        if let Some(ic) = app.default_window_icon() {
            if n > 0 {
                let (w, h) = (ic.width() as i32, ic.height() as i32);
                let mut b = ic.rgba().to_vec();
                let r = std::cmp::max(5, w * 30 / 100);
                pastille(&mut b, w, h, w - r - 1, h - r - 1, r, n);
                let _ = t.set_icon(Some(Image::new_owned(b, w as u32, h as u32)));
            } else {
                let _ = t.set_icon(Some(ic.clone()));
            }
        }
    }
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.set_title(&if n > 0 { format!("({}) {}", n, brand::NAME) } else { brand::NAME.to_string() });
        if n > prev && n > 0 && !w.is_visible().unwrap_or(true) {
            // fenêtre fermée avec la croix : on la remet, réduite, dans la barre des tâches (sans la mettre devant ni
            // prendre le clavier) pour que la pastille soit visible sur l'icône de l'appli
            let _ = w.minimize();
            let _ = w.show();
            log(&app, "pastille : fenetre remise reduite dans la barre des taches");
        }
        if n > 0 {
            let mut b = vec![0u8; 32 * 32 * 4];
            pastille(&mut b, 32, 32, 16, 16, 15, n);
            let _ = w.set_overlay_icon(Some(Image::new_owned(b, 32, 32)));
            if n > prev && !w.is_focused().unwrap_or(false) {
                let _ = w.request_user_attention(Some(UserAttentionType::Informational));
            }
        } else {
            let _ = w.set_overlay_icon(None);
        }
    }
}

#[tauri::command]
fn bd_open_external(app: AppHandle, url: String) {
    if url.starts_with("https://") {
        let _ = app.opener().open_url(url, None::<&str>);
    }
}

#[tauri::command]
fn bd_auto_update(app: AppHandle, n: u64, url: String, sha: String) {
    std::thread::spawn(move || fetch_update(&app, n, &url, &sha));
}

fn now_s() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// La page vient d'être rechargée par l'utilisateur (F5, « Actualiser », ou « Rechercher une mise à jour ») : pendant
/// trois minutes, une nouvelle version est installée dès qu'elle est prête, et l'appli redémarre dessus.
#[tauri::command]
fn bd_reloaded(app: AppHandle) {
    app.state::<St>().now_until.store(now_s() + 180, Ordering::SeqCst);
    log(&app, "page rechargee : mise a jour immediate si une version est disponible");
    std::thread::spawn(move || update_now(&app));
}

/// Installe tout de suite la mise à jour téléchargée si « Recharger » vient d'être demandé (jamais pendant un appel).
fn update_now(app: &AppHandle) {
    let st = app.state::<St>();
    if now_s() > st.now_until.load(Ordering::SeqCst) || st.call_on.load(Ordering::SeqCst) {
        return;
    }
    let n = match st.ready.lock() {
        Ok(g) => g.as_ref().map(|x| x.0),
        Err(_) => None,
    };
    if let Some(n) = n {
        st.now_until.store(0, Ordering::SeqCst);
        log(app, &format!("mise a jour immediate vers la version {}", n));
        toast(app, "de mise a jour", brand::NAME, &format!("Mise à jour vers la version {} : l'appli redémarre dans quelques secondes.", n));
        run_installer(app, true, false);
    }
}

// ---------- Mise à jour automatique ----------
// La page signale une nouvelle version (même serveur) : l'appli la télécharge en arrière-plan, vérifie son empreinte,
// puis l'installe sans fenêtre quand elle est en veille dans la zone de notification (jamais pendant un appel), ou au
// prochain démarrage.

fn pending_file(app: &AppHandle) -> PathBuf {
    data_dir(app).join("maj").join("pending.json")
}

fn fetch_update(app: &AppHandle, n: u64, url: &str, sha: &str) {
    let st = app.state::<St>();
    if n <= brand::BUILD || !ours(url) {
        return;
    }
    if let Ok(g) = st.ready.lock() {
        if let Some((have, _)) = g.as_ref() {
            if *have >= n {
                return;
            }
        }
    }
    if st.busy.swap(true, Ordering::SeqCst) {
        return;
    }
    let done = (|| -> Option<PathBuf> {
        let resp = ureq::get(url).timeout(Duration::from_secs(600)).call().ok()?;
        let mut buf = Vec::new();
        resp.into_reader().take(600 * 1024 * 1024).read_to_end(&mut buf).ok()?;
        if buf.len() < 1_000_000 {
            return None;
        }
        if !sha.trim().is_empty() {
            let got = format!("{:x}", Sha256::digest(&buf));
            if got != sha.trim().to_lowercase() {
                return None;
            }
        }
        let dir = data_dir(app).join("maj");
        fs::create_dir_all(&dir).ok()?;
        let f = dir.join(format!("installation-{}.exe", n));
        fs::write(&f, &buf).ok()?;
        fs::write(pending_file(app), serde_json::json!({ "n": n, "f": f.to_string_lossy() }).to_string()).ok()?;
        Some(f)
    })();
    if let Some(f) = done {
        if let Ok(mut g) = st.ready.lock() {
            *g = Some((n, f));
        }
        log(app, &format!("version {} telechargee", n));
    }
    st.busy.store(false, Ordering::SeqCst);
    update_now(app);
}

/// Lance l'installateur téléchargé, sans fenêtre, après une courte attente (le temps que l'appli se ferme).
/// `relaunch` : l'appli repart après l'installation ; `hidden_after` : elle repart discrètement dans la zone de notification.
fn run_installer(app: &AppHandle, relaunch: bool, hidden_after: bool) -> bool {
    let st = app.state::<St>();
    let item = match st.ready.lock() {
        Ok(mut g) => g.take(),
        Err(_) => None,
    };
    let (_, f) = match item {
        Some(x) => x,
        None => return false,
    };
    let _ = fs::remove_file(pending_file(app));
    if hidden_after && relaunch {
        let _ = fs::write(data_dir(app).join(".start-hidden"), "1");
    }
    let flags = if relaunch { "/S /R" } else { "/S" };
    let line = format!("/d /c \"ping -n 4 127.0.0.1 >nul & \"{}\" {}\"", f.to_string_lossy(), flags);
    let mut cmd = std::process::Command::new("cmd.exe");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.raw_arg(&line);
        cmd.creation_flags(0x0800_0000); // sans fenêtre de commande
    }
    #[cfg(not(windows))]
    {
        cmd.arg(&line);
    }
    if cmd.spawn().is_err() {
        return false;
    }
    if relaunch {
        st.quitting.store(true, Ordering::SeqCst);
        app.exit(0);
    }
    true
}

/// Au démarrage : une mise à jour téléchargée la dernière fois est installée avant d'ouvrir la fenêtre.
fn install_pending(app: &AppHandle, hidden: bool) -> bool {
    let p = pending_file(app);
    let ok = (|| -> Option<(u64, PathBuf)> {
        let v: serde_json::Value = serde_json::from_str(&fs::read_to_string(&p).ok()?).ok()?;
        let n = v.get("n")?.as_u64()?;
        let f = PathBuf::from(v.get("f")?.as_str()?);
        if n > brand::BUILD && f.exists() {
            Some((n, f))
        } else {
            None
        }
    })();
    match ok {
        Some(x) => {
            if let Ok(mut g) = app.state::<St>().ready.lock() {
                *g = Some(x);
            }
            run_installer(app, true, hidden)
        }
        None => {
            let _ = fs::remove_dir_all(data_dir(app).join("maj")); // déjà installée : ménage
            false
        }
    }
}

// ---------- Script ajouté à la page : le pont window.bastionDesktop et les liens externes ----------

fn init_script() -> String {
    format!(
        r#"(function () {{
  try {{
    if (window.top !== window) return;                      /* jamais dans un cadre (visio, pièces jointes) */
    var BASE = {base}, BUILD = {build};
    /* page de déconnexion du service de connexion (elle peut afficher « La déconnexion a échoué ») : l'appli n'a pas de
       barre d'adresse, on ajoute donc un bouton pour revenir à l'espace de la structure */
    if (location.hostname !== {host}) {{
      var h = location.hostname;
      if ((h === BASE || h.slice(-(BASE.length + 1)) === "." + BASE) && /\/logout/.test(location.pathname)) {{
        var add = function () {{
          if (document.getElementById("bd-retour")) return;
          var a = document.createElement("a"); a.id = "bd-retour"; a.href = {url}; a.textContent = "Revenir à la connexion";
          a.style.cssText = "position:fixed;left:50%;bottom:32px;transform:translateX(-50%);padding:12px 22px;border-radius:10px;background:#1B2430;color:#fff;font:600 15px system-ui,sans-serif;text-decoration:none;z-index:99999;box-shadow:0 4px 16px rgba(0,0,0,.25)";
          (document.body || document.documentElement).appendChild(a);
        }};
        if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", add); else add();
      }}
      return;
    }}
    var inv = function (c, a) {{ try {{ return window.__TAURI_INTERNALS__.invoke(c, a || {{}}).catch(function () {{}}); }} catch (e) {{ return Promise.resolve(); }} }};
    var s = function (v, n) {{ return String(v == null ? "" : v).slice(0, n); }};
    try {{
      var ua = navigator.userAgent;
      if (!/BastionDesktop/.test(ua)) Object.defineProperty(Navigator.prototype, "userAgent", {{ get: function () {{ return ua + " BastionDesktop/" + BUILD; }}, configurable: true }});
    }} catch (e) {{}}
    window.bastionDesktop = {{
      notify: function (o) {{ inv("bd_notify", {{ title: s(o && o.title, 120), body: s(o && o.body, 300) }}); }},
      incomingCall: function (o) {{ inv("bd_incoming_call", {{ name: s(o && o.name, 120) }}); }},
      callEnded: function () {{ inv("bd_call_ended"); }},
      badge: function (n) {{ inv("bd_badge", {{ n: Math.round(Number(n) || 0) }}); }},
      openExternal: function (u) {{ inv("bd_open_external", {{ url: s(u, 2000) }}); }},
      autoUpdate: function (o) {{ inv("bd_auto_update", {{ n: Math.round(Number(o && o.n) || 0), url: s(o && o.url, 2000), sha: s(o && o.sha, 64) }}); }},
      callState: function (on) {{ inv("bd_call_state", {{ on: !!on }}); }}
    }};
    /* fenêtre fermée avec la croix ou réduite : la page doit se savoir masquée (l'appli le lui dit) */
    try {{
      var nat = Object.getOwnPropertyDescriptor(Document.prototype, "visibilityState");
      window.__bdMasque = false;
      Object.defineProperty(document, "visibilityState", {{ get: function () {{ return window.__bdMasque ? "hidden" : (nat && nat.get ? nat.get.call(document) : "visible"); }}, configurable: true }});
      Object.defineProperty(document, "hidden", {{ get: function () {{ return document.visibilityState === "hidden"; }}, configurable: true }});
      window.__bdVis = function (m) {{
        m = !!m; if (window.__bdMasque === m) return; window.__bdMasque = m;
        try {{ document.dispatchEvent(new Event("visibilitychange")); }} catch (e) {{}}
      }};
    }} catch (e) {{}}
    /* page rechargée par l'utilisateur (F5, clic droit « Actualiser ») : l'appli installe tout de suite une nouvelle version */
    try {{ var nv = performance.getEntriesByType("navigation")[0]; if (nv && nv.type === "reload") inv("bd_reloaded"); }} catch (e) {{}}
    /* messages non lus : la page les compte dans son titre « (3) … » ; on le reporte sur l'icône de l'appli */
    var lastB = -1;
    setInterval(function () {{
      var m = /^\((\d+)\)/.exec(document.title || ""), n = m ? parseInt(m[1], 10) : 0;
      if (n !== lastB) {{ lastB = n; inv("bd_badge", {{ n: n }}); }}
    }}, 1500);
    /* liens vers d'autres sites : dans le navigateur de l'ordinateur, pas dans l'appli */
    document.addEventListener("click", function (e) {{
      var a = e.target && e.target.closest && e.target.closest("a[href]"); if (!a) return;
      var u; try {{ u = new URL(a.href, location.href); }} catch (x) {{ return; }}
      if (u.protocol === "mailto:" || u.protocol === "tel:") return;
      if (!/^https?:$/.test(u.protocol)) return;
      if (u.protocol === "https:" && (u.hostname === BASE || u.hostname.slice(-(BASE.length + 1)) === "." + BASE)) return;
      e.preventDefault(); e.stopPropagation(); inv("bd_open_external", {{ url: u.href }});
    }}, true);
  }} catch (e) {{}}
}})();"#,
        host = serde_json::to_string(brand::HOST).unwrap_or_default(),
        base = serde_json::to_string(brand::BASE).unwrap_or_default(),
        build = brand::BUILD,
        url = serde_json::to_string(brand::URL).unwrap_or_default()
    )
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show(app)))
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, Some(vec!["--hidden"])))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .manage(St { quitting: AtomicBool::new(false), call_on: AtomicBool::new(false), busy: AtomicBool::new(false), ready: Mutex::new(None), now_until: AtomicI64::new(0) })
        .invoke_handler(tauri::generate_handler![
            bd_reloaded,
            bd_notify,
            bd_incoming_call,
            bd_call_ended,
            bd_call_state,
            bd_badge,
            bd_open_external,
            bd_auto_update
        ])
        .setup(|app| {
            let h = app.handle().clone();
            let dir = data_dir(&h);
            // après une mise à jour faite en arrière-plan, l'appli repart discrètement dans la zone de notification
            let flag = dir.join(".start-hidden");
            let hidden = std::env::args().any(|a| a == "--hidden") || fs::remove_file(&flag).is_ok();

            // 1re ouverture : joignable dès l'allumage du PC (décochable dans le menu)
            let mark = dir.join(".installed");
            if !mark.exists() {
                let _ = h.autolaunch().enable();
                let _ = fs::write(&mark, "1");
            } else if h.autolaunch().is_enabled().unwrap_or(false) {
                let _ = h.autolaunch().enable(); // réécrit le chemin du programme (il a pu changer de nom lors d'une mise à jour)
            }

            log(&h, &format!("demarrage version {} discret={}", brand::BUILD, hidden));
            if install_pending(&h, hidden) {
                return Ok(());
            }

            // fenêtre principale
            let nav = h.clone();
            let win = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(brand::URL.parse().expect("adresse")))
                .title(brand::NAME)
                .inner_size(1200.0, 820.0)
                .min_inner_size(380.0, 520.0)
                .visible(!hidden)
                .initialization_script(&init_script())
                // téléchargements (pièces jointes, fichiers) : enregistrés dans « Téléchargements », puis dossier ouvert sur le fichier
                .on_download({
                    let dh = h.clone();
                    move |_w, ev| {
                        match ev {
                            DownloadEvent::Requested { destination, .. } => {
                                log(&dh, &format!("telechargement : debut vers {}", destination.display()));
                            }
                            DownloadEvent::Finished { path, success, .. } => {
                                log(&dh, &format!("telechargement : fin reussi={} {:?}", success, path));
                                let nom = path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                                if success {
                                    toast(&dh, "de telechargement", "Téléchargement terminé", &nom);
                                    if let Some(p) = path {
                                        let _ = dh.opener().reveal_item_in_dir(p);
                                    }
                                } else {
                                    toast(&dh, "de telechargement", "Téléchargement interrompu", &nom);
                                }
                            }
                            _ => {}
                        }
                        true
                    }
                })
                .on_navigation(move |url| {
                    let u = url.as_str();
                    if !(u.starts_with("http://") || u.starts_with("https://")) || ours(u) {
                        return true;
                    }
                    let _ = nav.opener().open_url(u.to_string(), None::<&str>); // autre site : navigateur de l'ordinateur
                    false
                })
                .build()?;
            let wh = h.clone();
            let w2 = win.clone();
            win.on_window_event(move |e| match e {
                WindowEvent::CloseRequested { api, .. } => {
                    if !wh.state::<St>().quitting.load(Ordering::SeqCst) {
                        api.prevent_close(); // fermer = rester joignable
                        let _ = w2.hide();
                        masque(&w2, true);
                    }
                }
                WindowEvent::Focused(true) => {
                    let _ = w2.request_user_attention(None);
                    if !w2.is_minimized().unwrap_or(false) {
                        masque(&w2, false);
                    }
                }
                WindowEvent::Focused(false) => {
                    if w2.is_minimized().unwrap_or(false) {
                        masque(&w2, true);
                    }
                }
                _ => {}
            });

            // zone de notification
            let open = MenuItemBuilder::with_id("open", format!("Ouvrir {}", brand::NAME)).build(app)?;
            let auto = CheckMenuItemBuilder::with_id("auto", "Lancer au démarrage de Windows")
                .checked(h.autolaunch().is_enabled().unwrap_or(false))
                .build(app)?;
            let home = MenuItemBuilder::with_id("home", "Revenir à l'accueil").build(app)?;
            let maj = MenuItemBuilder::with_id("maj", "Rechercher une mise à jour").build(app)?;
            let test = MenuItemBuilder::with_id("test", "Tester une notification").build(app)?;
            let jour = MenuItemBuilder::with_id("journal", "Ouvrir le journal de l'appli").build(app)?;
            let quit = MenuItemBuilder::with_id("quit", "Quitter (plus d'appels ni de notifications)").build(app)?;
            let menu = MenuBuilder::new(app).item(&open).item(&home).item(&maj).item(&auto).separator().item(&test).item(&jour).separator().item(&quit).build()?;
            let mut tray = TrayIconBuilder::with_id("tray").tooltip(brand::NAME).menu(&menu).show_menu_on_left_click(false);
            if let Some(ic) = app.default_window_icon() {
                tray = tray.icon(ic.clone());
            }
            tray.on_menu_event(|app, ev| match ev.id().as_ref() {
                "open" => show(app),
                "auto" => {
                    let m = app.autolaunch();
                    if m.is_enabled().unwrap_or(false) {
                        let _ = m.disable();
                    } else {
                        let _ = m.enable();
                    }
                }
                "home" => {
                    // page bloquée (erreur de connexion ou de déconnexion, page sans retour) : on recharge l'espace de la structure
                    log(app, "retour a l'accueil");
                    if let Some(w) = app.get_webview_window("main") {
                        let _ = w.eval(&format!("window.location.replace({})", serde_json::to_string(brand::URL).unwrap_or_default()));
                    }
                    show(app);
                }
                "maj" => {
                    // même effet que recharger la page : elle redemande la dernière version, qui s'installe aussitôt
                    log(app, "recherche de mise a jour");
                    app.state::<St>().now_until.store(now_s() + 180, Ordering::SeqCst);
                    if let Some(w) = app.get_webview_window("main") {
                        let _ = w.eval("window.location.reload()");
                    }
                }
                "test" => toast(app, "de test", brand::NAME, "Notification de test : si vous la voyez, les notifications de l'appli fonctionnent."),
                "journal" => {
                    log(app, "journal ouvert");
                    let _ = app.opener().open_path(data_dir(app).join("journal.txt").to_string_lossy().to_string(), None::<&str>);
                }
                "quit" => {
                    let st = app.state::<St>();
                    st.quitting.store(true, Ordering::SeqCst);
                    if !st.call_on.load(Ordering::SeqCst) {
                        run_installer(app, false, false); // mise à jour prête : installée à la fermeture
                    }
                    app.exit(0);
                }
                _ => {}
            })
            .on_tray_icon_event(|tray, ev| {
                if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = ev {
                    show(tray.app_handle());
                }
            })
            .build(app)?;

            // mise à jour prête : installée quand l'appli est en veille dans la zone de notification, hors appel
            let th = h.clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_secs(600));
                let st = th.state::<St>();
                let ready = st.ready.lock().map(|g| g.is_some()).unwrap_or(false);
                if ready && !st.call_on.load(Ordering::SeqCst) && hidden_now(&th) {
                    run_installer(&th, true, true);
                }
            });
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("demarrage impossible");
}
