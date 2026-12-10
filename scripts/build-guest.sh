#!/usr/bin/env bash
# Compile l'agent invité (fv-agent.exe, Windows ARM64) vers target/guest/fv-agent.exe.
# Éditeur de liens : llvm-mingw (surcharge possible : FV_LLVM_MINGW=<dossier racine>).
set -euo pipefail

export PATH="/opt/homebrew/opt/rustup/bin:$PATH"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

TARGET="aarch64-pc-windows-gnullvm"
MINGW="${FV_LLVM_MINGW:-/Users/louis/Projets/toolchains/llvm-mingw}"
CLANG="$MINGW/bin/aarch64-w64-mingw32-clang"
OBJDUMP="$MINGW/bin/aarch64-w64-mingw32-objdump"
for tool in "$CLANG" "$OBJDUMP"; do
    [ -x "$tool" ] || { echo "llvm-mingw introuvable : $tool (voir FV_LLVM_MINGW)" >&2; exit 1; }
done

echo "==> Compilation de fv-agent ($TARGET)"
export CARGO_TARGET_AARCH64_PC_WINDOWS_GNULLVM_LINKER="$CLANG"
cargo build --release -p fv-agent --target "$TARGET"

EXE="target/$TARGET/release/fv-agent.exe"
[ -f "$EXE" ] || { echo "$EXE absent" >&2; exit 1; }

echo "==> Vérification des DLL importées"
DLLS="$("$OBJDUMP" -p "$EXE" | sed -n 's/^[[:space:]]*DLL Name: //p' | sort -u)"
echo "$DLLS" | sed 's/^/    /'
BAD=""
while IFS= read -r dll; do
    [ -n "$dll" ] || continue
    case "$(echo "$dll" | tr '[:upper:]' '[:lower:]')" in
        kernel32.dll|user32.dll|gdi32.dll|advapi32.dll|ntdll.dll|mpr.dll|userenv.dll|wtsapi32.dll|ole32.dll|oleaut32.dll|shell32.dll|combase.dll|dwmapi.dll|version.dll|api-ms-win-*.dll) ;;
        *) BAD="$BAD $dll" ;;
    esac
done <<< "$DLLS"
if [ -n "$BAD" ]; then
    echo "DLL non système importées :$BAD" >&2
    exit 1
fi

mkdir -p target/guest
cp "$EXE" target/guest/fv-agent.exe
echo "Agent prêt : $ROOT/target/guest/fv-agent.exe ($(wc -c < target/guest/fv-agent.exe | tr -d ' ') octets)"
# Empreinte annoncée par l'agent dans son Hello (agent_build) : calculée par l'agent lui-même au
# lancement sur son propre fichier ; l'hôte compare avec celle de ce fichier pour se mettre à jour.
echo "SHA-256 : $(shasum -a 256 target/guest/fv-agent.exe | cut -d' ' -f1)"
