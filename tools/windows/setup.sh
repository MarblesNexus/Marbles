#!/bin/sh
# Baut das Installationsprogramm für Windows. Braucht podman.
# setup.sh ORDNER VERSION ZIEL.exe: Im Ordner liegen Marbles.exe, die Texte und uninstall.ps1
set -eu
here=$(cd "$(dirname "$0")" && pwd)
files=$(cd "$1" && pwd) out=$(cd "$(dirname "$3")" && pwd) name=$(basename "$3")
podman build -q -t marbles-setup -f "$here/Containerfile.setup" "$here" > /dev/null
podman run --rm --userns=keep-id --security-opt label=disable --network none \
    -v "$files:/files:ro" -v "$here/../..:/src:ro" -v "$out:/out" -e SOURCE_DATE_EPOCH=1767225600 \
    marbles-setup makensis -V2 -WX -INPUTCHARSET UTF8 -DVERSION="$2" -DFILES=/files -DICON=/src/app/desktop/assets/icon.ico -DOUT="/out/$name" /src/tools/windows/setup.nsi
