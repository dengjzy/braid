#!/usr/bin/env bash
# Called by build.sh with a fresh staging directory. Stage Cargo's stripped release verbatim.
set -euo pipefail
artifact=$1
package=$2
case "$3" in
  linux) launcher=start.sh; executable=braid ;;
  windows) launcher=Start.cmd; executable=braid.exe ;;
  *) exit 2 ;;
esac
mkdir -p "$package/bin"
install -m 755 "$artifact" "$package/bin/$executable"
install -m 755 "bundle/$launcher" "$package/$launcher"
if [[ "$3" == windows ]]; then
    sed -i 's/\r*$/\r/' "$package/$launcher"
fi
install -m 644 "bundle/使用说明.txt" "$package/使用说明.txt"
