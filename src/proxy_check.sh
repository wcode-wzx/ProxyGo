# Keep the standalone check usable on servers without Python. Match the tunnel
# budget and failure classes of the network check in mirror_agent.py.
fail() {
  printf '%s\n' "$1" >&2
  exit 1
}
is_zero() {
  case "$1" in *[1-9]*) return 1 ;; *) return 0 ;; esac
}
command -v curl >/dev/null 2>&1 || fail '代理测速需要远端 curl，未尝试直连'
proxy=$1
target=$2
case "$target" in
  https://*) protocols='=https' ;;
  *) protocols='=http,https' ;;
esac
for attempt in 1 2; do
  metrics=$(curl -q -gsL --proto "$protocols" --proto-redir "$protocols" \
    --proxy "$proxy" --noproxy '' --connect-timeout 15 --max-time 20 \
    --max-filesize 4194304 -o /dev/null \
    -w '%{http_code} %{time_starttransfer} %{http_connect} %{time_connect} %{time_appconnect}' -- "$target")
  code=$?
  case "$metrics" in *[!0-9.\ ]*) fail '未收到有效测速结果' ;; esac
  read -r status first tunnel tcp tls extra <<EOF
$metrics
EOF
  [ -n "$tls" ] && [ -z "$extra" ] || fail '未收到有效测速结果'
  case "$tunnel" in
    407) fail '代理需要认证' ;;
    408|502|503|504) reason="代理返回 HTTP $tunnel" ;;
    4??|5??) fail "代理返回 HTTP $tunnel" ;;
    *) case "$code" in
      0) case "$status" in
        2??) printf '%s\n' "$first"; exit 0 ;;
        407) fail '代理需要认证' ;;
        408|502|503|504) reason="HTTP $status" ;;
        *) fail "HTTP $status" ;;
      esac ;;
      5) reason='代理解析失败' ;;
      6) reason='DNS 解析失败' ;;
      7) reason='代理端口连接失败' ;;
      18) reason='响应不完整' ;;
      28)
        if is_zero "$tcp"; then reason='代理连接超时'
        elif [ "$protocols" = '=https' ] && is_zero "$tls"; then reason='代理或 TLS 握手超时'
        elif is_zero "$first"; then reason='等待响应超时'
        else reason='下载超时'
        fi ;;
      35) reason='TLS 握手失败' ;;
      52) reason='未收到响应' ;;
      55) reason='发送失败' ;;
      56) reason='连接中断' ;;
      92) reason='HTTP/2 连接中断' ;;
      60) fail '证书校验失败' ;;
      63) fail '响应超过测试上限' ;;
      97) fail '代理握手失败' ;;
      *) fail '网络请求失败' ;;
    esac ;;
  esac
  [ "$attempt" = 1 ] || fail "${reason}（已重试 1 次）"
done
