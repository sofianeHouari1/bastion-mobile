import 'dart:convert';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_background_service/flutter_background_service.dart';
import 'package:shared_preferences/shared_preferences.dart';
import 'package:flutter_local_notifications/flutter_local_notifications.dart';
import 'notify_service.dart';
import 'package:flutter_inappwebview/flutter_inappwebview.dart';
import 'package:permission_handler/permission_handler.dart';
import 'config.dart';
import 'build_info.dart';
import 'settings_page.dart';

/// Coque Android : affiche l'interface Bastion de l'instance en plein ecran.
/// - la connexion Keycloak se fait dans la page, la session est conservee entre deux lancements ;
/// - camera et micro sont autorises pour les appels (apres l'accord Android de l'utilisateur) ;
/// - le navigateur integre s'annonce avec "BastionMobile/x.y" : le serveur sait ainsi que la connexion vient du mobile.
class WebShell extends StatefulWidget {
  const WebShell({super.key, required this.config});
  final AppConfig config;

  @override
  State<WebShell> createState() => _WebShellState();
}

class _WebShellState extends State<WebShell> with WidgetsBindingObserver {
  static const _native = MethodChannel('fr.bastion/native');
  InAppWebViewController? _web;
  double _progress = 0;
  String? _error;
  int _generation = 0; // change pour recreer la page apres un changement de serveur
  bool _resumed = true;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    _askPermissions();
    _native.invokeMethod('clearNotifications').catchError((_) {});
    initNotifications(onTap: _onNotificationTap);
    _native.setMethodCallHandler((call) async {
      if (call.method == 'openLink') _openLink(call.arguments as String?);
      // Fichier partagé depuis une autre appli alors que Bastion est déjà ouvert : la page vient le chercher.
      if (call.method == 'share') _web?.evaluateJavascript(source: 'window.__bmShareReady && window.__bmShareReady()').catchError((_) => null);
      return null;
    });
  }

  /// Lien d'un e-mail Bastion (invitation, rappel) : on l'ouvre dans la page si c'est le meme serveur.
  void _openLink(String? link) {
    if (link == null || link.isEmpty) return;
    final u = Uri.tryParse(link);
    final server = Uri.tryParse(widget.config.serverUrl);
    if (u == null || server == null || u.scheme != 'https' || u.host != server.host) return;
    _web?.loadUrl(urlRequest: URLRequest(url: WebUri(link)));
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    super.dispose();
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    final fg = state == AppLifecycleState.resumed;
    _resumed = fg;
    if (fg) {
      // La page a pu etre mise en veille par Android : on la reveille et elle affiche tout de suite l'appel en cours.
      _web?.resumeTimers().catchError((_) {});
      _web?.evaluateJavascript(source: 'window.__bmResume && window.__bmResume();').catchError((_) => null);
    }
    FlutterBackgroundService().invoke('fg', {'v': fg});
    if (fg) {
      _native.invokeMethod('clearNotifications').catchError((_) {});
      Future.delayed(const Duration(seconds: 2), () => _native.invokeMethod('clearNotifications').catchError((_) {}));
    }
    _saveSession();
  }

  void _onNotificationTap(NotificationResponse r) {
    _native.invokeMethod('clearNotifications').catchError((_) {});
    try {
      final p = jsonDecode(r.payload ?? '{}') as Map<String, dynamic>;
      if (p['t'] == 'call') {
        // L'appel est deja en train de sonner cote serveur : on decroche des que la page le recoit.
        _web?.evaluateJavascript(source: 'window.__autoAccept = true;');
      }
    } catch (_) {}
  }

  /// Memorise la session (cookie) et les choix de sonnerie pour que le service d'arriere-plan puisse se connecter.
  Future<void> _saveSession() async {
    try {
      final cookies = await CookieManager.instance().getCookies(url: WebUri(widget.config.serverUrl));
      final header = cookies.map((c) => '${c.name}=${c.value}').join('; ');
      final prefs = await SharedPreferences.getInstance();
      if (header.isNotEmpty) {
        await prefs.setString(kPrefCookie, header);
        await prefs.setString(kPrefServer, widget.config.serverUrl);
        final svc = FlutterBackgroundService();
        if (!await svc.isRunning()) await svc.startService();
        svc.invoke('fg', {'v': WidgetsBinding.instance.lifecycleState == AppLifecycleState.resumed});
      }
    } catch (_) {}
  }

  /// Nom du fichier annonce par le serveur (Content-Disposition), sinon dernier morceau de l'adresse.
  static String _fileName(DownloadStartRequest req) {
    final cd = req.contentDisposition ?? '';
    final star = RegExp(r"filename\*=(?:UTF-8|utf-8)''([^;]+)").firstMatch(cd);
    if (star != null) {
      try { return Uri.decodeComponent(star.group(1)!.trim()); } catch (_) {}
    }
    final plain = RegExp(r'filename="?([^";]+)"?').firstMatch(cd);
    if (plain != null) return plain.group(1)!.trim();
    if ((req.suggestedFilename ?? '').isNotEmpty) return req.suggestedFilename!;
    final segs = req.url.pathSegments.where((x) => x.isNotEmpty).toList();
    final last = segs.isEmpty ? 'document' : segs.last;
    return (req.mimeType == 'application/pdf' && !last.toLowerCase().endsWith('.pdf')) ? '$last.pdf' : last;
  }

  /// Fichier demande par la page : telecharge par Android (avec la session) dans le dossier Telechargements.
  Future<void> _download(DownloadStartRequest req) async {
    final server = Uri.tryParse(widget.config.serverUrl);
    // adresse de Bastion ou l'un de ses sous-domaines (studio.…) : rien d'autre n'est téléchargé
    if (server == null || req.url.scheme != 'https' || (req.url.host != server.host && !req.url.host.endsWith('.${server.host}'))) return;
    final messenger = ScaffoldMessenger.of(context);
    try {
      final cookies = await CookieManager.instance().getCookies(url: req.url);
      final name = await _native.invokeMethod('download', {
        'url': req.url.toString(),
        'name': _fileName(req),
        'mime': req.mimeType ?? '',
        'cookie': cookies.map((c) => '${c.name}=${c.value}').join('; '),
        'ua': req.userAgent ?? '',
      });
      messenger.showSnackBar(SnackBar(content: Text('Téléchargement de « $name » : il arrive dans Téléchargements.')));
    } catch (e) {
      messenger.showSnackBar(const SnackBar(content: Text('Téléchargement impossible.')));
    }
  }

  Future<void> _askPermissions() async {
    // Demande au demarrage : l'utilisateur n'est plus interrompu au milieu du premier appel.
    await [Permission.camera, Permission.microphone, Permission.notification].request();
    // Sans cette exemption, Android coupe parfois la connexion en arriere-plan et les appels n'arrivent plus.
    if (!await Permission.ignoreBatteryOptimizations.isGranted) {
      await Permission.ignoreBatteryOptimizations.request();
    }
  }

  Future<void> _openSettings() async {
    final changed = await Navigator.of(context).push<bool>(MaterialPageRoute(builder: (_) => SettingsPage(config: widget.config)));
    if (changed == true && mounted) {
      setState(() {
        _error = null;
        _progress = 0;
        _generation++;
      });
    }
  }

  Future<void> _retry() async {
    setState(() {
      _error = null;
      _progress = 0;
    });
    await _web?.reload();
  }

  @override
  Widget build(BuildContext context) {
    final host = Uri.tryParse(widget.config.serverUrl)?.host ?? '';
    return PopScope(
      canPop: false,
      onPopInvokedWithResult: (didPop, result) async {
        if (didPop) return;
        // 1) la page Bastion traite le retour elle-meme (ferme la discussion, une fenetre, revient a la liste)
        try {
          final r = await _web?.evaluateJavascript(source: 'window.__androidBack ? window.__androidBack() : false');
          if (r == true) return;
        } catch (_) {}
        // 2) pages de connexion (Keycloak) : retour classique du navigateur
        final url = (await _web?.getUrl())?.toString() ?? '';
        if (url.isNotEmpty && !url.startsWith(widget.config.serverUrl) && _web != null && await _web!.canGoBack()) {
          await _web!.goBack();
          return;
        }
        // 3) sur la liste des discussions : l'appli passe en arriere-plan (elle reste connectee pour les notifications)
        _native.invokeMethod('minimize').catchError((_) {});
      },
      child: Scaffold(
        body: SafeArea(
          child: Stack(children: [
            InAppWebView(
              key: ValueKey('web-$_generation-${widget.config.serverUrl}'),
              initialUrlRequest: URLRequest(url: WebUri(widget.config.serverUrl)),
              initialSettings: InAppWebViewSettings(
                javaScriptEnabled: true,
                domStorageEnabled: true,
                databaseEnabled: true,
                mediaPlaybackRequiresUserGesture: false,
                allowsInlineMediaPlayback: true,
                applicationNameForUserAgent: 'BastionMobile/0.3 build/$kBuild',
                useShouldOverrideUrlLoading: true,
                supportZoom: false,
                thirdPartyCookiesEnabled: true,
                useOnDownloadStart: true,
                supportMultipleWindows: true,   // liens « nouvel onglet » (e-mails) : ouverts dans le navigateur
              ),
              onCreateWindow: (c, req) async {
                final u = req.request.url;
                if (u != null && _external(u, host)) {
                  await InAppBrowser.openWithSystemBrowser(url: u);
                }
                return false;   // aucune deuxieme fenetre dans l'appli
              },
              onDownloadStartRequest: (c, req) => _download(req),
              onWebViewCreated: (c) {
                _web = c;
                _native.invokeMethod('initialLink').then((l) => _openLink(l as String?)).catchError((_) {});
                // Haut-parleur : renvoie l'etat reel obtenu (true = son sur le haut-parleur) pour que le bouton l'affiche.
                c.addJavaScriptHandler(handlerName: 'speaker', callback: (args) async {
                  try {
                    final r = await _native.invokeMethod('speaker', {'on': args.isNotEmpty && args[0] == true});
                    return r == true;
                  } catch (_) {
                    return null;
                  }
                });
                // Fin d'appel : rend le son au mode normal (sinon le telephone peut rester bloque sur le haut-parleur ou l'ecouteur).
                c.addJavaScriptHandler(handlerName: 'callAudio', callback: (args) async {
                  try { await _native.invokeMethod('callAudio'); } catch (_) {}
                  return null;
                });
                // Appel / visio en cours : le micro continue de capter écran verrouillé (service natif de premier plan).
                c.addJavaScriptHandler(handlerName: 'callActive', callback: (args) async {
                  try { return await _native.invokeMethod('callActive', args.isNotEmpty && args[0] == true); } catch (_) { return false; }
                });
                // Partage Android (« Partager » depuis une autre appli) : la page récupère les fichiers en attente.
                // Fonctions natives présentes dans cette version de l'appli (la page s'adapte aux anciennes versions)
                c.addJavaScriptHandler(handlerName: 'caps', callback: (args) async => ['installUpdate', 'share', 'autoUpdate', 'shareFile', 'takePhoto']);
                // Appareil photo natif (fiche remplie d'un parcours…) : JPEG réduit, remis à l'endroit, en base64
                c.addJavaScriptHandler(handlerName: 'takePhoto', callback: (args) async {
                  try { return await _native.invokeMethod('takePhoto'); } catch (_) { return {'error': 'camera'}; }
                });
                // Partager un fichier de Bastion vers une autre appli (WhatsApp, e-mail...) : menu « Partager » d'Android
                c.addJavaScriptHandler(handlerName: 'shareFile', callback: (args) async {
                  try {
                    final o = (args.isNotEmpty && args[0] is Map) ? Map<String, dynamic>.from(args[0] as Map) : <String, dynamic>{};
                    return await _native.invokeMethod('shareFile', {'url': (o['url'] ?? '').toString(), 'name': (o['name'] ?? '').toString(), 'mime': (o['mime'] ?? '').toString()});
                  } catch (_) { return false; }
                });
                // Mise à jour de l'appli : téléchargement par l'appli puis installateur Android (un seul geste)
                c.addJavaScriptHandler(handlerName: 'installUpdate', callback: (args) async {
                  try {
                    final o = (args.isNotEmpty && args[0] is Map) ? Map<String, dynamic>.from(args[0] as Map) : <String, dynamic>{};
                    return await _native.invokeMethod('installUpdate', {'url': (o['url'] ?? '').toString(), 'sha': (o['sha'] ?? '').toString()});
                  } catch (_) { return 'erreur'; }
                });
                c.addJavaScriptHandler(handlerName: 'takeShare', callback: (args) async {
                  try { return await _native.invokeMethod('takeShare'); } catch (_) { return null; }
                });
                c.addJavaScriptHandler(handlerName: 'vibrate', callback: (args) async {
                  try { return await _native.invokeMethod('vibrate', args.isNotEmpty && args[0] == true); } catch (_) { return false; }
                });
                c.addJavaScriptHandler(handlerName: 'openExternal', callback: (args) async {
                  try { return await _native.invokeMethod('openExternal', {'url': args.isNotEmpty ? '${args[0]}' : ''}); } catch (_) { return false; }
                });
                c.addJavaScriptHandler(handlerName: 'audioReset', callback: (args) async {
                  try { await _native.invokeMethod('audioReset'); } catch (_) {}
                  return true;
                });
                // Appel recu par la page : si l'appli n'est pas au premier plan, vraie notification d'appel (plein ecran + Decrocher).
                c.addJavaScriptHandler(handlerName: 'incomingCall', callback: (args) async {
                  if (_resumed) return false;
                  final m = (args.isNotEmpty && args[0] is Map) ? args[0] as Map : const {};
                  final prefs = await SharedPreferences.getInstance();
                  await showCallNotification(prefs, name: (m['name'] ?? 'Correspondant').toString(), from: (m['from'] ?? '').toString());
                  return true;
                });
                // Fin d'appel (decroche, refuse, raccroche) : on retire la notification et sa sonnerie.
                c.addJavaScriptHandler(handlerName: 'callEnded', callback: (args) async {
                  await notifications.cancel(kCallNotifId);
                  return true;
                });
                c.addJavaScriptHandler(handlerName: 'prefs', callback: (args) async {
                  if (args.isEmpty || args[0] is! Map) return;
                  final m = args[0] as Map;
                  final prefs = await SharedPreferences.getInstance();
                  if (m['ring'] is String) await prefs.setString(kPrefRing, m['ring']);
                  if (m['tone'] is String) await prefs.setString(kPrefTone, m['tone']);
                  _saveSession();
                });
              },
              onLoadStop: (c, u) => _saveSession(),
              onProgressChanged: (c, p) => setState(() => _progress = p / 100),
              onLoadStart: (c, u) => setState(() => _error = null),
              onReceivedError: (c, request, error) {
                // On ne signale que les echecs de la page principale (pas ceux d'une image ou d'un script).
                if (request.isForMainFrame ?? false) {
                  setState(() => _error = error.description);
                }
              },
              onPermissionRequest: (c, request) async {
                // La page Bastion de l'instance configuree peut utiliser camera et micro, rien d'autre.
                // La salle video (visio a plusieurs) est sur un sous-domaine de la meme instance (ex. visio.<domaine>).
                final o = request.origin.host;
                final ok = o == host || (host.isNotEmpty && o.endsWith('.$host'));
                return PermissionResponse(
                  resources: request.resources,
                  action: ok ? PermissionResponseAction.GRANT : PermissionResponseAction.DENY,
                );
              },
              shouldOverrideUrlLoading: (c, action) async {
                final scheme = action.request.url?.scheme ?? '';
                final u = action.request.url;
                // Lien vers un autre site touche par l'utilisateur : on l'ouvre dans le navigateur, l'appli reste sur Bastion.
                if (u != null && (action.isForMainFrame) && (action.hasGesture ?? false) && _external(u, host)) {
                  await InAppBrowser.openWithSystemBrowser(url: u);
                  return NavigationActionPolicy.CANCEL;
                }
                // Seuls http(s) restent dans l'appli ; tel:, intent:, etc. sont ignores.
                return (scheme == 'https' || scheme == 'http') ? NavigationActionPolicy.ALLOW : NavigationActionPolicy.CANCEL;
              },
            ),
            if (_progress < 1 && _error == null) LinearProgressIndicator(value: _progress == 0 ? null : _progress, minHeight: 3),
            if (_error != null) _ErrorView(message: _error!, server: widget.config.serverUrl, onRetry: _retry, onSettings: _openSettings),
          ]),
        ),
      ),
    );
  }
}

class _ErrorView extends StatelessWidget {
  const _ErrorView({required this.message, required this.server, required this.onRetry, required this.onSettings});
  final String message;
  final String server;
  final VoidCallback onRetry;
  final VoidCallback onSettings;

  @override
  Widget build(BuildContext context) {
    return Container(
      color: Theme.of(context).scaffoldBackgroundColor,
      padding: const EdgeInsets.all(24),
      child: Center(
        child: Column(mainAxisSize: MainAxisSize.min, children: [
          const Icon(Icons.cloud_off_outlined, size: 56),
          const SizedBox(height: 16),
          const Text('Bastion est injoignable', style: TextStyle(fontSize: 20, fontWeight: FontWeight.w600)),
          const SizedBox(height: 8),
          Text(server, textAlign: TextAlign.center),
          const SizedBox(height: 4),
          Text(message, textAlign: TextAlign.center, style: const TextStyle(fontSize: 12)),
          const SizedBox(height: 24),
          FilledButton(onPressed: onRetry, child: const Text('Réessayer')),
          TextButton(onPressed: onSettings, child: const Text('Changer de serveur')),
        ]),
      ),
    );
  }
}

/// Vrai pour un lien http(s) hors de l'instance Bastion (ni son domaine, ni un de ses sous-domaines).
bool _external(WebUri u, String host) {
  if (u.scheme != 'https' && u.scheme != 'http') return false;
  final h = u.host;
  if (h.isEmpty || host.isEmpty) return false;
  final base = host.split('.').length > 2 ? host.substring(host.indexOf('.') + 1) : host;
  return !(h == host || h.endsWith('.$host') || h == base || h.endsWith('.$base'));
}

