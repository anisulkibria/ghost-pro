#!/bin/bash
# Send a finished program to a running Vuuut Pro, which keeps it as a version.
#
#   PRO_URL=https://pro.example.com PRO_BUILD_KEY=vpb_… deploy/send-build.sh cms target/release/vuuut
#
# The first word is what it is: “cms” for Vuuut, “platform” for Vuuut Pro.
# It has to be built for the server's system (Linux, the same processor).
set -euo pipefail
KIND=${1:?cms or platform} FILE=${2:?the program}
: "${PRO_URL:?is the address of the platform}" "${PRO_BUILD_KEY:?is made on its Updates page}"
SUM=$( (sha256sum "$FILE" 2> /dev/null || shasum -a 256 "$FILE") | cut -d' ' -f1)
COMMIT=$(git rev-parse HEAD 2> /dev/null || true)
# What changed, one line each. Percent-encoded, as it goes in the address.
NOTES=$(git log --format=%s -n 15 2> /dev/null | cut -c1-120 | python3 -c 'import sys,urllib.parse; print(urllib.parse.quote(sys.stdin.read().strip()))' || true)
# The key goes in through a file curl reads, not on its command line, where
# anybody on this machine could see it.
curl --fail-with-body --silent --show-error --max-time 1800 \
    --config <(printf 'header = "Authorization: Bearer %s"\n' "$PRO_BUILD_KEY") \
    --header "Content-Type: application/octet-stream" \
    --upload-file "$FILE" --request POST \
    "${PRO_URL%/}/api/platform/builds?kind=$KIND&sum=$SUM&commit=$COMMIT&notes=$NOTES"
echo
