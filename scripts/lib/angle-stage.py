#!/usr/bin/env python3
"""Prépare l'arbre ANGLE pour une construction avec la chaîne d'outils du système (phase 7a).

Sans gclient ni binaire précompilé : les dépendances nécessaires (build, testing, zlib, zstd,
jsoncpp, spirv, astc, vulkan-headers) sont clonées aux révisions exactes lues dans le fichier DEPS
d'ANGLE (sources git uniquement), puis la chaîne d'outils « Chromium » de gn est remplacée par
clang/ld du système. Recette dérivée de la formule libangle du tap bigsaltyfishes/homebrew-qemu-virgl
(lue avant reprise), mais avec les révisions lues dans DEPS au lieu d'être figées.

Usage : angle-stage.py <dossier ANGLE> <python3 à utiliser> <dossier des en-têtes rapidjson>
"""
import os
import re
import subprocess
import sys

angle, python3, rapidjson_inc = sys.argv[1:4]
angle = os.path.abspath(angle)

# --- lecture de DEPS (un fichier Python : Var(), dictionnaires) --------------------------------
ns = {}
src = open(os.path.join(angle, "DEPS")).read()


class _Var(str):
    pass


def Var(name):  # noqa: N802 - nom imposé par le format DEPS
    return VARS[name]


ns["Var"] = Var
VARS = {}
# première passe : variables
code = compile(src, "DEPS", "exec")
ns["VARS"] = VARS
exec_ns = {"Var": lambda n: VARS[n], "Str": str}
# DEPS référence Var() dans « vars » lui-même ; on évalue en deux temps (valeurs simples d'abord).
exec_ns["Var"] = lambda n: VARS.get(n, "")
exec(code, exec_ns)
VARS.update(exec_ns["vars"])
exec_ns = {"Var": lambda n: VARS[n], "Str": str}
exec(code, exec_ns)
deps = exec_ns["deps"]

WANT = {
    "build": "build",
    "testing": "testing",
    "third_party/vulkan-headers/src": "third_party/vulkan-headers/src",
    "third_party/zlib": "third_party/zlib",
    "third_party/zstd/src": "third_party/zstd/src",
    "third_party/jsoncpp": "third_party/jsoncpp",
    "third_party/spirv-headers/src": "third_party/spirv-headers/src",
    "third_party/spirv-tools/src": "third_party/spirv-tools/src",
    "third_party/astc-encoder/src": "third_party/astc-encoder/src",
}


def fetch(url, rev, dest):
    if os.path.isdir(os.path.join(dest, ".git")):
        cur = subprocess.run(["git", "-C", dest, "rev-parse", "HEAD"], capture_output=True, text=True).stdout.strip()
        if cur == rev:
            # même révision : on annule seulement nos correctifs précédents (relance idempotente)
            subprocess.run(["git", "-C", dest, "checkout", "-q", "--force", "."], check=True)
            return
    os.makedirs(dest, exist_ok=True)
    run = lambda *a: subprocess.run(["git", "-C", dest, *a], check=True)  # noqa: E731
    if not os.path.isdir(os.path.join(dest, ".git")):
        run("init", "-q")
    subprocess.run(["git", "-C", dest, "remote", "remove", "origin"], capture_output=True)
    run("remote", "add", "origin", url)
    run("fetch", "-q", "--depth", "1", "origin", rev)
    run("checkout", "-q", "--force", rev)


for key, rel in WANT.items():
    entry = deps[key]
    url = entry["url"] if isinstance(entry, dict) else entry
    url = url.replace("{chromium_git}", VARS["chromium_git"])
    repo, rev = url.rsplit("@", 1)
    print(f"  {key} @ {rev[:10]}")
    fetch(repo, rev, os.path.join(angle, rel))

# jsoncpp : le dépôt amont est une dépendance imbriquée de third_party/jsoncpp
fetch("https://github.com/open-source-parsers/jsoncpp.git", VARS["jsoncpp_revision"],
      os.path.join(angle, "third_party/jsoncpp/source"))

# gclient_args.gni
open(os.path.join(angle, "build/config/gclient_args.gni"), "w").write("""# Généré à partir de DEPS (phase 7a)
checkout_angle_internal = false
checkout_angle_mesa = false
checkout_angle_restricted_traces = false
generate_location_tags = false
checkout_android = false
checkout_android_native_support = false
checkout_google_benchmark = false
checkout_openxr = false
checkout_telemetry_dependencies = false
""")


def patch(path, pattern, repl, what, flags=0, optional=False):
    full = os.path.join(angle, path)
    if not os.path.exists(full):
        if optional:
            return
        sys.exit(f"{path} absent : {what}")
    text = open(full).read()
    new, n = re.subn(pattern, lambda m: repl, text, flags=flags)
    if n == 0:
        if repl and repl in text:
            return  # correctif déjà appliqué
        if optional:
            return
        sys.exit(f"Correctif impossible ({what}) dans {path} : le fichier a changé en amont")
    open(full, "w").write(new)


tc = "build/toolchain/apple/toolchain.gni"
patch(tc, r"^[ \t]+prefix = rebase_path", "#    prefix = rebase_path", "préfixe de la chaîne Chromium", re.M)
patch(tc, r"^[ \t]+compiler_prefix = ", "#    compiler_prefix = ", "compiler_prefix", re.M)
patch(tc, re.escape('_cc = "${prefix}clang"'), '_cc = "clang"', "clang du système")
patch(tc, re.escape('_cxx = "${prefix}clang++"'), '_cxx = "clang++"', "clang++ du système")
patch(tc, re.escape("cc = compiler_prefix + _cc"), "cc = _cc", "cc")
patch(tc, re.escape("cxx = compiler_prefix + _cxx"), "cxx = _cxx", "cxx")
patch(tc, re.escape("ld = _cxx"), "ld = cxx", "éditeur de liens")
patch(tc, re.escape('nm = "${prefix}llvm-nm"'), 'nm = "nm"', "nm")
patch(tc, re.escape('otool = "${prefix}llvm-otool"'), 'otool = "otool"', "otool")
patch(tc, re.escape('_strippath = "${prefix}llvm-strip"'), '_strippath = "strip"', "strip")
patch(tc, re.escape('_installnametoolpath = "${prefix}llvm-install-name-tool"'),
      '_installnametoolpath = "install_name_tool"', "install_name_tool")
patch(tc, r'rebase_path\("//tools/clang/dsymutil/bin/dsymutil",\s+root_build_dir\)', '"dsymutil"', "dsymutil", re.S)

# Command Line Tools seuls (pas de Xcode) : `xcodebuild -version` échoue. On remplace la lecture de
# la version d'Xcode par des valeurs fixes ; le SDK (xcrun --show-sdk-path) reste celui du système.
# Conséquence : le compilateur Metal (xcrun metal) n'est pas disponible, ANGLE compilera donc ses
# shaders internes Metal à l'exécution (chemin prévu par ANGLE sans ANGLE_METAL_HAS_PREBUILT…).
patch("build/config/apple/sdk_info.py",
      r"    lines = \(\n        subprocess\.check_output\(\['xcodebuild', '-version'\]\)\n        \.decode\('UTF-8'\)\n        \.splitlines\(\)\n    \)",
      """    try:
        lines = (
            subprocess.check_output(['xcodebuild', '-version'], stderr=subprocess.DEVNULL)
            .decode('UTF-8')
            .splitlines()
        )
    except (subprocess.CalledProcessError, OSError):
        lines = ['Xcode 16.0', 'Build version 16A0000']  # Command Line Tools seuls""",
      "version d'Xcode absente", re.S)

patch("build/config/apple/sdk_info.py",
      re.escape("""    settings['sdk_platform_path'] = (
        subprocess.check_output(
            ['xcrun', '-sdk', platform, '--show-sdk-platform-path']
        )
        .decode('UTF-8')
        .strip()
    )"""),
      """    try:
        settings['sdk_platform_path'] = (
            subprocess.check_output(
                ['xcrun', '-sdk', platform, '--show-sdk-platform-path'],
                stderr=subprocess.DEVNULL,
            )
            .decode('UTF-8')
            .strip()
        )
    except (subprocess.CalledProcessError, OSError):
        settings['sdk_platform_path'] = os.path.dirname(settings['sdk_path'])  # CLT seuls""",
      "chemin de plateforme du SDK")

import shutil
shutil.copy(os.path.join(os.path.dirname(os.path.abspath(__file__)), "find_sdk_clt.py"),
            os.path.join(angle, "build/mac/find_sdk_clt.py"))
patch("build/config/mac/mac_sdk.gni", re.escape('"//build/mac/find_sdk.py"'), '"//build/mac/find_sdk_clt.py"',
      "recherche du SDK sans Xcode")

# Sans compilateur Metal (Xcode absent) : ANGLE embarque la source de ses shaders internes et les
# compile à l'exécution (DisplayMtl::initializeShaderLibrary) quand rien n'est précompilé.
patch("src/libANGLE/renderer/metal/metal_backend.gni",
      r"metal_internal_shader_compilation_supported =\s*angle_has_build &&",
      "metal_internal_shader_compilation_supported = false &&",
      "shaders Metal internes compilés à l'exécution", re.S)

# CPython « hermétique » attendu par build.gni
for sub in ("host/bin",):
    d = os.path.join(angle, "third_party/cpython3", sub)
    os.makedirs(d, exist_ok=True)
    for n in ("python3", "python"):
        link = os.path.join(d, n)
        if os.path.lexists(link):
            os.remove(link)
        os.symlink(python3, link)

os.makedirs(os.path.join(angle, "third_party/rust-toolchain"), exist_ok=True)
open(os.path.join(angle, "third_party/rust-toolchain/VERSION"), "w").write("rustc 0.0.0 (00000000 0000-00-00)\n")

rj = os.path.join(angle, "third_party/rapidjson/src")
os.makedirs(rj, exist_ok=True)
link = os.path.join(rj, "include")
if os.path.lexists(link):
    os.remove(link)
os.symlink(rapidjson_inc, link)

patch("testing/test.gni", r'^import\("//build/rust/rust_static_library.gni"\)',
      '#import("//build/rust/rust_static_library.gni")', "dépendance Rust des tests", re.M, optional=True)
patch("gni/angle.gni", r"# See https://crbug.com/386992829.*?^  \}", "", "bloc sanitize_c_array_bounds",
      re.S | re.M, optional=True)
print("ANGLE prêt pour gn.")
