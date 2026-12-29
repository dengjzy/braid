#!/usr/bin/env bash
# Called by build.sh with a fresh staging directory. Stage Cargo's stripped release verbatim.
set -euo pipefail
artifact=$1
package=$2
case "$3" in
  linux|macos) launcher=start.sh; executable=braid ;;
  windows) launcher=Start.cmd; executable=braid.exe ;;
  *) exit 2 ;;
esac
mkdir -p "$package/bin"
install -m 755 "$artifact" "$package/bin/$executable"
install -m 755 "bundle/$launcher" "$package/$launcher"
if [[ "$3" == macos ]]; then
    mv "$package/start.sh" "$package/Start.command"
fi
if [[ "$3" == windows ]]; then
    sed -i 's/\r*$/\r/' "$package/$launcher"
fi
install -m 644 "bundle/使用说明.txt" "$package/使用说明.txt"

# Keep the user guides readable offline. Source files and developer labs
# stay in the repository, so link to their published paths in staged copies.
revision=${4:-local}
if [[ $revision == local ]]; then revision=main; fi
source_url=https://github.com/dengjzy/braid/blob/$revision
for guide in CLOUD MEMBERSHIP MEMBERSHIP_CLI DESKTOP API_V1 DIAGNOSTICS; do
    sed -E -e "s@]\(\.\./crates/@]($source_url/crates/@g" \
        -e "s@]\(\.\./sdk/@]($source_url/sdk/@g" \
        -e "s@]\((CLI_LAB|TESTING)\.md\)@]($source_url/docs/\1.md)@g" \
        "docs/$guide.md" > "$package/$guide.md"
    chmod 644 "$package/$guide.md"
done
