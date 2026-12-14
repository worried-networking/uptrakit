#!/usr/bin/env bash
# shellcheck source=/dev/null
# shellcheck disable=SC2034

# The helper-script engine (community-scripts/core) reads two roots:
#   COMMUNITY_SCRIPTS_URL       where the app scripts live (ct/, install/)
#   COMMUNITY_SCRIPTS_CORE_URL  where the engine itself lives
# The scripts root is assigned, not defaulted: these scripts exist only in
# this repository, so a value inherited from the environment would make the
# engine look for install/uptrakit-install.sh in the wrong place. The engine
# writes this value into the container's /usr/bin/update, and Uptrakit's
# helper-script discovery accepts exactly this base. Keep the line a plain
# one-line literal.
export COMMUNITY_SCRIPTS_URL="https://raw.githubusercontent.com/worried-networking/uptrakit/main/scripts/pvehs"
# The engine follows upstream main. COMMUNITY_SCRIPTS_CORE_URL overrides it.
# The engine records the value in /usr/bin/update, see the deployment doc.
_cs_core_url="${COMMUNITY_SCRIPTS_CORE_URL:-https://raw.githubusercontent.com/community-scripts/core/main}"
# Download first, then source: `source <(curl ...)` cannot tell a failed
# download from an empty script, and the script would go on without an engine.
if ! _cs_build_func="$(curl -fsSL "${_cs_core_url}/core/build.func")" || [[ -z "$_cs_build_func" ]]; then
  echo "ERROR: could not download the helper-script engine from ${_cs_core_url}/core/build.func" >&2
  exit 1
fi
source <(printf '%s\n' "$_cs_build_func")
unset _cs_build_func _cs_core_url

# Default Settings
# `:-` keeps a value that is already set. On update the engine fills var_os
# and var_version from the running container before this point, and its OS
# check compares them with the system. A plain assignment would overwrite
# them. On install it lets `var_*` from the environment take effect.
APP="uptrakit"
var_disk="${var_disk:-4}"
var_cpu="${var_cpu:-1}"
var_ram="${var_ram:-1024}"
var_os="${var_os:-debian}"
var_version="${var_version:-13}"
var_unprivileged="${var_unprivileged:-1}"
var_tags="${var_tags:-monitoring}"

# App Output & Interface
header_info "$APP"
variables
color
catch_errors

# Non-fatal: every branch is a tested condition or a message, so build.func's
# errexit trap never fires here — an unprovisioned host keeps its existing
# sudoers drop-in and the operator gets a retry command.
function provision_embedded_agent() {
  msg_info "Provisioning host for the embedded agent"
  if ! /usr/local/bin/uptrakit-controller-standalone agent bootstrap-host --help >/dev/null 2>&1; then
    msg_error "Installed binary lacks 'agent bootstrap-host' (pre-rollout release) — run update again after the next release"
  elif timeout 120 /usr/local/bin/uptrakit-controller-standalone agent bootstrap-host --user uptrakit; then
    msg_ok "Provisioned host for the embedded agent"
  else
    msg_error "Host bootstrap failed — run '/usr/local/bin/uptrakit-controller-standalone agent bootstrap-host --user uptrakit' as root to retry"
  fi
}

function update_script() {
  header_info
  if ! check_for_gh_tag "uptrakit-controller-standalone" \
    "worried-networking/uptrakit" "uptrakit-controller-standalone-v"; then
    msg_ok "No update required"
    provision_embedded_agent
    exit 0
  fi
  msg_info "Updating uptrakit"
  systemctl stop uptrakit
  arch=$(get_system_arch)
  case "$arch" in
    amd64) rust_target="x86_64-unknown-linux-gnu" ;;
    arm64) rust_target="aarch64-unknown-linux-gnu" ;;
    *) msg_error "Unsupported architecture: $arch"; exit 1 ;;
  esac
  # One fixed staging directory, emptied at the start of every run. No EXIT
  # trap here: it would replace the engine's own exit handler. A failed run
  # leaves at most this directory, and the next run removes it.
  tmp_dir="/root/.uptrakit-update-staging"
  rm -rf "$tmp_dir"
  mkdir -p "$tmp_dir" || { msg_error "Failed to create staging dir"; exit 1; }
  RELEASE_TAG=$(get_latest_gh_tag "worried-networking/uptrakit" \
    "uptrakit-controller-standalone-v")
  [ -z "$RELEASE_TAG" ] && { msg_error "No uptrakit release found"; exit 1; }
  fetch_and_deploy_gh_release \
    "uptrakit-controller-standalone" \
    "worried-networking/uptrakit" \
    "prebuild" "$RELEASE_TAG" "$tmp_dir" \
    "uptrakit-controller-standalone-*-${rust_target}.tar.gz"
  install -m 755 "$tmp_dir/uptrakit-controller-standalone" /usr/local/bin/
  rm -rf "$tmp_dir"
  # Note: update_script runs inside the CT — start() detects no pveversion, skips install path.
  systemctl start uptrakit
  msg_ok "Updated uptrakit"
  provision_embedded_agent
  exit 0
}

start
build_container
description
