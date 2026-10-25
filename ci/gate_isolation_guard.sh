#!/bin/sh
# kernal-api's gate lanes must never run against a developer host
# (zackees/ci.yml#168, GATE-005).
#
# kernal-api compiles a Rust workspace that links system webview headers
# (GTK/WebKit) and, in full mode, drives a display. A host run would compile
# against whatever the machine happens to have installed, so a passing run
# would prove nothing about the pinned CI image.
#
# The lanes in ci/local_gate.py run inside bosn, where the gate image sets the
# marker. This guard refuses everything else.
#
# CI=true covers GitHub runners and act; KERNAL_API_TEST_ISOLATED=1 is set only
# by the isolated bosn gate image.
if [ "${CI:-}" != "true" ] && [ "${KERNAL_API_TEST_ISOLATED:-}" != "1" ]; then
    echo "kernal-api's gate lanes refuse to run on a developer host (zackees/ci.yml#168, GATE-005)." >&2
    echo "Run them isolated:" >&2
    echo "  uv run --no-project --python 3.12 python ci/local_gate.py" >&2
    exit 97
fi
exec "$@"