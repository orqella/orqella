#!/usr/bin/env bash
# Source in Linux CI. Pin the verifier before giving any step signing secrets.
set -euo pipefail
bin="${RUNNER_TEMP:?}/minisign-2.0.1"
mkdir -p "$bin"
curl --fail --silent --show-error --location --proto '=https' \
  https://github.com/jedisct1/minisign/releases/download/2.0.1/minisign-2.0.1-linux.tar.gz -o "$bin/tool.tgz"
echo "a6e6f0eb5affcd13b730fcd04acc0537c9260ef03eee0b510af2c35255c4273d  $bin/tool.tgz" | sha256sum -c -
tar -xzf "$bin/tool.tgz" -C "$bin" --strip-components=2 "minisign-linux/$(uname -m)/minisign"
export PATH="$bin:$PATH"
echo "$bin" >> "${GITHUB_PATH:?}"
