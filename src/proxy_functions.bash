function proxygo() {
  [[ ${__proxygo_active-} == 1 ]] && return 0
  local name flags i=0
  for name in HTTP_PROXY HTTPS_PROXY ALL_PROXY http_proxy https_proxy all_proxy; do
    if [[ ${!name+x} ]]; then
      __proxygo_values[i]=${!name}
      flags=$(declare -p "$name")
      flags=${flags#declare }
      __proxygo_state[i]=${flags%% *}
    else
      __proxygo_state[i]=unset
    fi
    export "$name=__PROXYGO_URL__"
    i=$((i + 1))
  done
  __proxygo_active=1
}
function unproxygo() {
  [[ ${__proxygo_active-} == 1 ]] || return 0
  local name i=0
  for name in HTTP_PROXY HTTPS_PROXY ALL_PROXY http_proxy https_proxy all_proxy; do
    if [[ ${__proxygo_state[i]} == unset ]]; then
      unset "$name"
    else
      printf -v "$name" '%s' "${__proxygo_values[i]}"
      [[ ${__proxygo_state[i]} == *x* ]] || export -n "$name"
    fi
    i=$((i + 1))
  done
  unset __proxygo_active __proxygo_values __proxygo_state
}
function pg() { \proxygo "$@"; }
function upg() { \unproxygo "$@"; }
