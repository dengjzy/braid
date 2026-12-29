#!/usr/bin/env bash
# The first STUN endpoint has no listener. No private LAN shortcut exists in this fixture.
set -eu
export NAT=1 MULTI_STUN=1
unset LAN
exec bash "$(dirname "$0")/isolation.sh"
