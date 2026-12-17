#!/bin/sh
# Refresh a real capture of `makiba screen model` for kureha's test fixtures.
#
# Run it on the host where makiba runs (a kureha worker cannot run makiba). It prints the output
# with a "_captured" line (makiba version, date) and every prose string replaced by "<text>":
# a string is kept only when it is one short token (an id, a ref, a state word, a time), and
# any other string, anything with a space or over 64 characters, becomes "<text>".
#
#   scripts/capture-screen-model.sh > tests/fixtures/screen_model_real.json
#   scripts/capture-screen-model.sh --stdin < some-output.json > out.json   (redact a saved output)
#
# Names that are single tokens (an account in "owner/repo", a project name) are not prose: name
# each one to replace with REDACT, a comma-separated list of from=to pairs, for example
#   REDACT='my-account=example,my-private-project=project-a' scripts/capture-screen-model.sh
#
# Read the result before you commit it: a name or path that fits no rule above must be replaced by
# hand. Nothing here is a promise that the capture holds no private data.
set -eu

version=$(makiba --version 2>/dev/null || echo "makiba (version unknown)")
date=$(date -u +%Y-%m-%d)

# The output can be larger than an environment variable may hold: it goes through a pipe.
if [ "${1:-}" = "--stdin" ]; then
    cat
else
    makiba screen model
fi | CAPTURE_VERSION="$version" CAPTURE_DATE="$date" python3 -I -c '
import json, os, re, sys

pairs = [p.split("=", 1) for p in os.environ.get("REDACT", "").split(",") if "=" in p]
token = re.compile(r"^[^\s]{1,64}$")

def clean(x):
    if isinstance(x, dict):
        return {replace(k): clean(v) for k, v in x.items()}
    if isinstance(x, list):
        return [clean(v) for v in x]
    if isinstance(x, str):
        return replace(x) if token.match(x) else "<text>"
    return x

def replace(s):
    for a, b in pairs:
        s = s.replace(a, b)
    return s

data = json.load(sys.stdin)
data.pop("_captured", None)  # a saved capture being redacted again
line = "%s, makiba screen model, %s; prose replaced by <text>" % (
    os.environ["CAPTURE_VERSION"], os.environ["CAPTURE_DATE"])
out = {"_captured": line}
out.update(clean(data))
print(json.dumps(out, indent=1, ensure_ascii=False, sort_keys=True))
'
