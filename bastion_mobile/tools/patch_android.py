"""Adapte le projet Android genere par `flutter create` : permissions, service d'arriere-plan, sonneries, activite principale."""
import glob, os, re, shutil

# --- Manifeste
p = 'android/app/src/main/AndroidManifest.xml'
s = open(p).read()
names = ['INTERNET', 'CAMERA', 'RECORD_AUDIO', 'MODIFY_AUDIO_SETTINGS', 'ACCESS_NETWORK_STATE', 'BLUETOOTH_CONNECT', 'WAKE_LOCK',
         'POST_NOTIFICATIONS', 'FOREGROUND_SERVICE', 'FOREGROUND_SERVICE_REMOTE_MESSAGING', 'FOREGROUND_SERVICE_MICROPHONE', 'RECEIVE_BOOT_COMPLETED',
         'USE_FULL_SCREEN_INTENT', 'REQUEST_IGNORE_BATTERY_OPTIMIZATIONS', 'VIBRATE', 'REQUEST_INSTALL_PACKAGES',
         'UPDATE_PACKAGES_WITHOUT_USER_ACTION', 'ENFORCE_UPDATE_OWNERSHIP']
perms = ''.join('    <uses-permission android:name="android.permission.%s"/>\n' % x for x in names)
s = s.replace('<application', perms + '    <application', 1)
s = s.replace('android:label="bastion_mobile"', 'android:label="Bastion"')
if 'xmlns:tools' not in s:
    s = s.replace('<manifest ', '<manifest xmlns:tools="http://schemas.android.com/tools" ', 1)
service = ('        <service android:name="id.flutter.flutter_background_service.BackgroundService" android:exported="true" '
           'android:foregroundServiceType="remoteMessaging" tools:replace="android:foregroundServiceType" tools:node="merge"/>\n')
s = s.replace('</application>', service + '    </application>', 1)
s = s.replace('<activity ', '<activity android:showWhenLocked="true" android:turnScreenOn="true" ', 1)
# Liens des e-mails (invitations, rappels) : ouverts directement dans l'appli (App Links verifies par
# https://bastion-secure.group/.well-known/assetlinks.json)
links = ('        <intent-filter android:autoVerify="true">\n'
         '            <action android:name="android.intent.action.VIEW"/>\n'
         '            <category android:name="android.intent.category.DEFAULT"/>\n'
         '            <category android:name="android.intent.category.BROWSABLE"/>\n'
         '            <data android:scheme="https" android:host="bastion-secure.group" android:pathPrefix="/webrtc-ihm/"/>\n'
         '        </intent-filter>\n')
# Menu « Partager » d'Android : Bastion apparait dans la liste pour envoyer un fichier ou un texte a un contact
share = ''.join('        <intent-filter>\n'
                '            <action android:name="android.intent.action.%s"/>\n'
                '            <category android:name="android.intent.category.DEFAULT"/>\n'
                '            <data android:mimeType="*/*"/>\n'
                '        </intent-filter>\n' % a for a in ('SEND', 'SEND_MULTIPLE'))
s = s.replace('</activity>', links + share + '        </activity>', 1)
# une seule fenetre Bastion : un partage arrive dans l'appli deja ouverte (sans relancer une 2e session pendant un appel)
s = s.replace('android:launchMode="singleTop"', 'android:launchMode="singleTask"', 1)
open(p, 'w').write(s)

# --- Sonneries natives
os.makedirs('android/app/src/main/res/raw', exist_ok=True)
for f in glob.glob('android_res/raw/*.wav'):
    shutil.copy(f, 'android/app/src/main/res/raw/')

# --- Desugaring (requis par flutter_local_notifications)
for g in ('android/app/build.gradle.kts', 'android/app/build.gradle'):
    if not os.path.exists(g):
        continue
    t = open(g).read()
    if g.endswith('.kts'):
        t = re.sub(r'compileOptions\s*\{', 'compileOptions {\n        isCoreLibraryDesugaringEnabled = true', t, 1)
        t += '\ndependencies {\n    coreLibraryDesugaring("com.android.tools:desugar_jdk_libs:2.1.4")\n    implementation("androidx.core:core:1.13.1")\n}\n'
    else:
        t = re.sub(r'compileOptions\s*\{', 'compileOptions {\n        coreLibraryDesugaringEnabled true', t, 1)
        t += '\ndependencies {\n    coreLibraryDesugaring "com.android.tools:desugar_jdk_libs:2.1.4"\n    implementation "androidx.core:core:1.13.1"\n}\n'
    open(g, 'w').write(t)

# --- Activite principale (haut-parleur, effacement de la notification d'appel)
kt = glob.glob('android/app/src/main/kotlin/**/MainActivity.kt', recursive=True)[0]
pkg = re.search(r'package\s+([\w.]+)', open(kt).read()).group(1)
open(kt, 'w').write(open('android_res/MainActivity.kt.tmpl').read().replace('__PKG__', pkg))
# service « appel en cours » (micro écran verrouillé), déclaré avec le nom complet de sa classe
m = open('android/app/src/main/AndroidManifest.xml').read()
if 'CallService' not in m:
    m = m.replace('</application>', '        <service android:name="%s.CallService" android:exported="false" android:foregroundServiceType="microphone"/>\n    </application>' % pkg, 1)
    open('android/app/src/main/AndroidManifest.xml', 'w').write(m)
# Partage d'un fichier de Bastion vers une autre appli (WhatsApp...) : fournisseur de fichiers limité au dossier cache/partage
os.makedirs('android/app/src/main/res/xml', exist_ok=True)
open('android/app/src/main/res/xml/bastion_partage.xml', 'w').write('<?xml version="1.0" encoding="utf-8"?>\n<paths><cache-path name="partage" path="partage/"/></paths>\n')
m = open('android/app/src/main/AndroidManifest.xml').read()
if 'bastion_partage' not in m:
    m = m.replace('</application>', '        <provider android:name="androidx.core.content.FileProvider" android:authorities="${applicationId}.partage" android:exported="false" android:grantUriPermissions="true">\n'
                  '            <meta-data android:name="android.support.FILE_PROVIDER_PATHS" android:resource="@xml/bastion_partage"/>\n        </provider>\n    </application>', 1)
    open('android/app/src/main/AndroidManifest.xml', 'w').write(m)
print('patch Android applique, package', pkg)

# --- Icone de l'application (bouclier Bastion)
for d in glob.glob('android_res/icons/mipmap-*'):
    dest = os.path.join('android/app/src/main/res', os.path.basename(d))
    os.makedirs(dest, exist_ok=True)
    shutil.copy(os.path.join(d, 'ic_launcher.png'), dest)
# les icones adaptatives generees par Flutter (si presentes) supplanteraient les PNG : on les retire
for f in glob.glob('android/app/src/main/res/mipmap-anydpi*/ic_launcher*.xml'):
    os.remove(f)
print('icone Bastion appliquee')

# --- Petite icone des notifications (bouclier blanc sur fond transparent) :
#     ic_stat_bastion pour les notifications de l'appli, ic_bg_service_small pour la notification permanente du service
for d in glob.glob('android_res/notif/drawable-*'):
    dest = os.path.join('android/app/src/main/res', os.path.basename(d))
    os.makedirs(dest, exist_ok=True)
    for n in ('ic_stat_bastion.png', 'ic_bg_service_small.png'):
        shutil.copy(os.path.join(d, 'ic_stat_bastion.png'), os.path.join(dest, n))
print('icone de notification Bastion appliquee')
