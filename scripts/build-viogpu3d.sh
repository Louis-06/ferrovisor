#!/usr/bin/env bash
# Phase 7a : construit le pilote invité viogpu3d (KMD WDDM + UMD Neptune D3D11/D3D12 + ICD Vulkan
# Venus) pour Windows 11 ARM64 **dans la VM jetable `win11-test`** (le WDK et MSVC n'existent pas
# sur macOS : voir docs/phase-7a.md), puis rapatrie le paquet signé sur le Mac.
#
#   scripts/build-viogpu3d.sh [vm] [arch]       vm : win11-test (défaut) ; arch : arm64 (défaut) | arm64x
#
# Étapes (idempotentes) :
#  1. outils officiels Microsoft installés dans l'invité par l'agent (fvctl agent … exec) :
#     Visual Studio 2022 Community (MSVC, SDK 26100, composant Windows Driver Kit), WDK 26100 (winget), Git, Python ;
#  2. sources (git, révisions figées) : utmapp/build-viogpu3d (recette), utmapp/viogpu-wddm@neptune
#     (KMD), utmapp/mesa@neptune (UMD) ;
#  3. construction par la recette officielle build.ps1, signée par un certificat de test GÉNÉRÉ dans
#     l'invité (New-SelfSignedCertificate) : jamais le certificat versionné du dépôt tiers ;
#  4. rapatriement dans target/guest/viogpu3d-<arch>/ (+ le .cer) via un serveur HTTP local temporaire
#     (127.0.0.1, joint par l'invité sur 10.0.2.2).
# Aucun binaire tiers n'est exécuté ni installé hors outils Microsoft ci-dessus.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
VM="${1:-win11-test}"
ARCH="${2:-arm64}"
FVCTL="${FVCTL:-$ROOT/target/release/fvctl}"
PORT="${FV_XFER_PORT:-18765}"
KMD_REV="${FV_KMD_REV:-d25bb08c4a9cfb034f4db9ea9e2982a8be02e86b}"   # utmapp/viogpu-wddm@neptune
UMD_REV="${FV_UMD_REV:-68b837cda82b83e4778f60dc40b471b0545ea9c3}"   # utmapp/mesa@neptune
OUT="$ROOT/target/guest/viogpu3d-$ARCH"
WINGET='"C:\Program Files\WindowsApps\Microsoft.DesktopAppInstaller_1.30.319.0_arm64__8wekyb3d8bbwe\winget.exe"'
[ "$VM" = "win11" ] && { echo "Refus : la VM « win11 » ne doit jamais être touchée." >&2; exit 1; }
[ -x "$FVCTL" ] || { echo "fvctl introuvable ($FVCTL) : cargo build --release -p fvctl" >&2; exit 1; }

gx() { "$FVCTL" agent "$VM" exec "$@"; }     # exécution dans l'invité (LocalSystem)
"$FVCTL" agent "$VM" status >/dev/null || { echo "La VM $VM doit tourner avec l'agent (fvctl start $VM)." >&2; exit 1; }

STAGE="$(mktemp -d)"
# Outil de construction en Rust (étape 19j, remplace les deux scripts PowerShell) : cargo xtask guest-win
BUILDER="$ROOT/target/guest/3d/fv_build_viogpu3d.exe"
[ -f "$BUILDER" ] || { echo "Outil $BUILDER absent : cargo xtask guest-win" >&2; exit 1; }
cp "$BUILDER" "$STAGE/"
python3 - "$STAGE" "$PORT" <<'PY' &
import http.server, os, sys
root, port = sys.argv[1], int(sys.argv[2])
class H(http.server.SimpleHTTPRequestHandler):
    def __init__(self, *a, **k): super().__init__(*a, directory=root, **k)
    def do_PUT(self):
        p = os.path.join(root, os.path.basename(self.path)); n = int(self.headers.get('Content-Length', 0))
        with open(p, 'wb') as f:
            while n:
                b = self.rfile.read(min(n, 1 << 20))
                if not b: break
                f.write(b); n -= len(b)
        self.send_response(201); self.end_headers()
    def log_message(self, *a): pass
http.server.ThreadingHTTPServer(('127.0.0.1', port), H).serve_forever()
PY
SRV=$!
trap 'kill $SRV 2>/dev/null; rm -rf "$STAGE"' EXIT
sleep 1

echo "==> Outils de compilation dans l'invité"
# Visual Studio 2022 Community (installeur officiel Microsoft, hash/signature vérifiés par winget/Microsoft) :
# les Build Tools ne suffisent pas, le composant « Windows Driver Kit » (VSIX WDK, toolsets
# WindowsKernelModeDriver10.0 etc.) n'existe que pour une édition complète de Visual Studio.
VS_COMPONENTS='--add Microsoft.VisualStudio.Workload.NativeDesktop --add Microsoft.VisualStudio.Component.VC.Tools.ARM64 --add Microsoft.VisualStudio.Component.VC.Tools.ARM64EC --add Microsoft.VisualStudio.Component.Windows11SDK.26100 --add Microsoft.VisualStudio.Component.VC.Runtimes.ARM64.Spectre --add Microsoft.VisualStudio.Component.VC.Runtimes.ARM64EC.Spectre --add Component.Microsoft.Windows.DriverKit'
if ! gx 'if exist C:\VS2022\VC\Tools\MSVC (echo MSVC-OK)' | grep -q MSVC-OK; then
    gx 'mkdir C:\fvbuild & curl.exe -L -s -o C:\fvbuild\vs_Community.exe https://download.microsoft.com/download/f3f04bbe-7fdf-4462-9a07-dc3fb104a498/3c293b2b-0c9a-4193-bcb4-0da5b5e29e6c/vs_Community.exe' >/dev/null
    gx --timeout 1800 "C:\\fvbuild\\vs_Community.exe --quiet --wait --norestart --nocache --installPath C:\\VS2022 $VS_COMPONENTS" >/dev/null || true
fi
WINGET_ARGS='--silent --accept-package-agreements --accept-source-agreements --disable-interactivity'
gx 'if exist "C:\Program Files (x86)\Windows Kits\10\Include\10.0.26100.0\km\wdm.h" (echo WDK-OK)' | grep -q WDK-OK ||
    gx --timeout 1800 "$WINGET install --id Microsoft.WindowsWDK.10.0.26100 $WINGET_ARGS" >/dev/null
gx 'if exist "C:\Program Files\Git\cmd\git.exe" (echo GIT-OK)' | grep -q GIT-OK ||
    gx --timeout 900 "$WINGET install --id Git.Git $WINGET_ARGS" >/dev/null
gx 'if exist "C:\Program Files\Python312-arm64\Lib\encodings" (echo PY-OK)' | grep -q PY-OK ||
    gx --timeout 900 "$WINGET install --id Python.Python.3.12 $WINGET_ARGS --scope machine" >/dev/null

echo "==> Sources (révisions figées)"
GIT='"C:\Program Files\Git\cmd\git.exe"'
gx --timeout 1500 "mkdir C:\\fvsrc & cd /d C:\\fvsrc & if not exist build-viogpu3d $GIT clone --depth 1 https://github.com/utmapp/build-viogpu3d & if not exist viogpu-wddm ($GIT init viogpu-wddm & cd viogpu-wddm & $GIT remote add origin https://github.com/utmapp/viogpu-wddm & $GIT fetch --depth 1 origin $KMD_REV & $GIT checkout FETCH_HEAD & cd ..) & if not exist mesa ($GIT init mesa & cd mesa & $GIT remote add origin https://github.com/utmapp/mesa & $GIT fetch --depth 1 origin $UMD_REV & $GIT checkout FETCH_HEAD & cd ..)" >/dev/null

echo "==> Construction ($ARCH) : plusieurs dizaines de minutes au premier passage"
gx "curl.exe -s -o C:\\fvbuild\\fv_build_viogpu3d.exe http://10.0.2.2:$PORT/fv_build_viogpu3d.exe & del /q C:\\fvbuild\\run.log 2>nul & set FV_ARCH=$ARCH& start \"\" /b cmd /c \"C:\\fvbuild\\fv_build_viogpu3d.exe > C:\\fvbuild\\run.log 2>&1 < NUL\"" >/dev/null
until gx 'findstr /c:"EXIT=" C:\fvbuild\run.log' 2>/dev/null | grep -q "EXIT="; do sleep 20; done
gx 'powershell -NoProfile -Command "Get-Content C:\fvbuild\run.log -Tail 15"'
gx 'findstr /c:"EXIT=0" C:\fvbuild\run.log' | grep -q "EXIT=0" || { echo "Échec de la construction (voir C:\\fvbuild\\build-$ARCH.log dans l'invité)" >&2; exit 1; }

echo "==> Rapatriement du paquet"
mkdir -p "$OUT"
LIST="$(gx "powershell -NoProfile -Command \"Get-ChildItem -Recurse -File C:\\fvsrc\\build-viogpu3d\\out | Where-Object { \$_.DirectoryName -like '*viogpu3d-$ARCH' } | ForEach-Object { \$_.FullName }\"" | grep -E '^C:' | tr -d '\r')"
echo "$LIST" | while read -r f; do
    [ -n "$f" ] || continue
    gx "curl.exe -s -T \"$f\" http://10.0.2.2:$PORT/" >/dev/null
    cp "$STAGE/$(basename "${f//\\//}")" "$OUT/"
done
gx 'curl.exe -s -T C:\fvbuild\fv-test-signing.cer http://10.0.2.2:'"$PORT"'/' >/dev/null
cp "$STAGE/fv-test-signing.cer" "$OUT/"
ls -la "$OUT"
