#!/usr/bin/env python3
"""Remplace build/mac/find_sdk.py d'ANGLE/Chromium quand seules les Command Line Tools sont
installées (phase 7a). Même sortie : chemin du SDK, dossier des outils, build du SDK, version."""
import subprocess


def xc(*a):
    return subprocess.check_output(["xcrun", *a]).decode().strip()


print(xc("--show-sdk-path"))
print("/Library/Developer/CommandLineTools/usr/bin/")
print(xc("--show-sdk-build-version"))
print(xc("--show-sdk-version"))
