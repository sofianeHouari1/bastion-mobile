// Prépare l'appli de bureau pour une marque : node prepare.js myselftherapy 121
// Écrit les réglages Tauri, les droits du pont page ↔ Windows (limités à l'adresse de la marque), les constantes du
// programme et le script de l'installateur (qui retire l'ancienne appli à moteur Chrome embarqué).
const fs = require("fs"), path = require("path");
const m = (process.argv[2] || "bastion").toLowerCase().replace(/[^a-z0-9-]/g, "");
const build = parseInt(process.argv[3] || "0", 10) || 0;
const b = JSON.parse(fs.readFileSync(path.join(__dirname, "brands", m + ".json"), "utf8"));
const u = new URL(b.url), host = u.hostname, base = host.split(".").slice(-2).join(".");
const T = path.join(__dirname, "src-tauri");
const w = (f, s) => fs.writeFileSync(path.join(T, f), s);
fs.copyFileSync(path.join(__dirname, b.icon), path.join(__dirname, "icon.png"));

w("tauri.conf.json", JSON.stringify({
  $schema: "https://schema.tauri.app/config/2",
  productName: b.name,
  version: "1.0." + build,
  identifier: b.appId,
  mainBinaryName: b.bin,          // nom du programme propre à chaque marque : installer l'une ne ferme plus l'autre
  build: { frontendDist: "../dist" },
  app: { windows: [], security: { csp: null } },
  bundle: {
    active: true, targets: ["nsis"],
    icon: ["icons/32x32.png", "icons/128x128.png", "icons/128x128@2x.png", "icons/icon.icns", "icons/icon.ico"],
    windows: { nsis: { installMode: "currentUser", installerHooks: "./installer-hooks.nsh", languages: ["French"], displayLanguageSelector: false } }
  }
}, null, 1));

const CMDS = ["bd_notify", "bd_incoming_call", "bd_call_ended", "bd_call_state", "bd_badge", "bd_open_external", "bd_auto_update", "bd_reloaded"];
fs.mkdirSync(path.join(T, "capabilities"), { recursive: true });
w("capabilities/principal.json", JSON.stringify({
  identifier: "principal",
  description: "Pont page ↔ Windows : uniquement la fenêtre principale, uniquement l'adresse de la marque",
  windows: ["main"],
  remote: { urls: ["https://" + host + "/*"] },
  permissions: ["core:default"].concat(CMDS.map(c => "allow-" + c.replace(/_/g, "-")))
}, null, 1));

const q = s => JSON.stringify(String(s));
w("src/brand.rs", "// Écrit par prepare.js : ne pas modifier à la main.\n" +
  "pub const NAME: &str = " + q(b.name) + ";\npub const URL: &str = " + q(b.url) + ";\npub const HOST: &str = " + q(host) + ";\n" +
  "pub const BASE: &str = " + q(base) + ";\npub const BUILD: u64 = " + build + ";\n");

const old = "$LOCALAPPDATA\\Programs\\" + b.oldDir, unin = old + "\\Uninstall " + b.oldName + ".exe";
w("installer-hooks.nsh", [
  "; Écrit par prepare.js. L'ancienne appli (moteur Chrome embarqué) est arrêtée et retirée : la nouvelle la remplace.",
  "!macro NSIS_HOOK_PREINSTALL",
  "  ; premières versions : le programme s'appelait bastion-bureau.exe pour toutes les marques. On ferme seulement celui de CE dossier.",
  "  nsExec::Exec `powershell -NoProfile -WindowStyle Hidden -Command \"Get-Process bastion-bureau -ErrorAction SilentlyContinue | Where-Object { $$_.Path -like '$INSTDIR\\*' } | Stop-Process -Force\"`",
  "  Pop $0",
  '  IfFileExists "' + unin + '" ancienne_trouvee ancienne_fin',
  "  ancienne_trouvee:",
  "    nsExec::Exec 'taskkill /F /T /IM \"" + b.oldName + ".exe\"'",
  "    Pop $0",
  "    Sleep 1500",
  "    ExecWait '\"" + unin + "\" /S _?=" + old + "'",
  '    RMDir /r "' + old + '"',
  '    DeleteRegValue HKCU "Software\\Microsoft\\Windows\\CurrentVersion\\Run" "electron.app.' + b.oldName + '"',
  '    FileOpen $0 "$TEMP\\' + m + '-migre.flag" w',
  "    FileClose $0",
  "  ancienne_fin:",
  "!macroend",
  "; Après une migration depuis l'ancienne appli (mise à jour automatique, sans fenêtre) : la nouvelle est lancée, sinon plus rien ne tournerait.",
  "!macro NSIS_HOOK_POSTINSTALL",
  '  Delete "$INSTDIR\\bastion-bureau.exe"',
  '  IfFileExists "$TEMP\\' + m + '-migre.flag" migre_oui migre_fin',
  "  migre_oui:",
  '    Delete "$TEMP\\' + m + '-migre.flag"',
  "    Exec '\"$INSTDIR\\${MAINBINARYNAME}.exe\"'",
  "  migre_fin:",
  "!macroend",
  ""
].join("\r\n"));
console.log("marque :", b.name, "· compilation", build, "· hôte", host);
