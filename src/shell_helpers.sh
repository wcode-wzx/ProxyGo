# Shared by the apply and remove scripts sent to sh -s.
set -eu
umask 077

hash_file() {
  if command -v sha256sum >/dev/null 2>&1; then digest=$(sha256sum < "$1")
  elif command -v shasum >/dev/null 2>&1; then digest=$(shasum -a 256 < "$1")
  else digest=$(cksum < "$1"); fi
  printf '%s\n' "${digest%% *}"
}

# Only send this receipt before touching .bashrc. A transport failure alone
# cannot tell the client whether a pending recovery record is safe to clear.
reject() {
  printf 'proxygo-blocked:%s:%s\n' "$operation" "$1" >&2
  exit 1
}

lock_shell() {
  mkdir -p "$HOME/.proxygo"
  lock="$HOME/.proxygo/shell.lock"
  if ! mkdir "$lock" 2>/dev/null; then
    reject "无法获取远程 Shell 锁，另一台设备可能正在配置，请稍后重试。"
  fi
  tmp=
  trap 'if [ -n "$tmp" ]; then rm -f "$tmp"; fi; rmdir "$lock"' 0
  trap 'exit 1' HUP INT TERM
}

strip_block() {
  tmp=$(mktemp "$file.proxygo.XXXXXX")
  current=missing
  range=
  if [ ! -e "$file" ]; then return; fi
  current=$(hash_file "$file")
  # Validate all marker pairs before reporting conflicts. All host entries
  # share the same four function names in a given remote account.
  if ! range=$(LC_ALL=C awk -v target="$marker" -v owner="$owner" -v mode="$mode" '
    /^# >>> proxygo:/ {
      if (open || $0 !~ /^# >>> proxygo:[a-zA-Z0-9_-]+ >>>$/ || seen[$3]++) exit 1
      open = $3
      first = NR + 1
      device = ""
      if (open == target) start = pos + 0
    }
    /^# proxygo-owner:/ {
      if (!open || NR != first || $0 !~ /^# proxygo-owner: [a-f0-9-]+$/) exit 1
      device = $3
    }
    !open && /^[[:space:]]*(alias[[:space:]]+(proxygo|unproxygo|pg|upg)=|function[[:space:]]+(proxygo|unproxygo|pg|upg)([[:space:](]|$)|(proxygo|unproxygo|pg|upg)[[:space:]]*\(\))/ { collision = 1 }
    { pos += length($0) + 1 }
    /^# <<< proxygo:/ {
      if (!open || $0 != "# <<< " open " <<<") exit 1
      if (open == target || mode == "apply") {
        if (device && device != owner) foreign = 1
        if (open != target) other = 1
        else {
          last = pos + 1
          if (!device) legacy = 1
        }
      }
      open = ""
    }
    END {
      if (open) exit 1
      if (foreign) print "foreign"
      else if (other) print "other"
      else if (mode == "apply" && collision) print "collision"
      else if (last) print (legacy ? "legacy " : "") start, last
    }
  ' "$file"); then
    reject "无法安全处理 ${file}，请检查 ProxyGo 标记是否成对且唯一。原文件未修改。"
  fi
  case "$range" in
    foreign) reject "Shell 配置冲突：其他设备已为此账号配置代理。请由原设备移除，或复制环境变量到当前终端使用。" ;;
    other) reject "Shell 配置冲突：此账号已有其他主机条目的代理配置。请先移除原配置，或复制环境变量到当前终端使用。" ;;
    collision) reject "Shell 配置冲突：.bashrc 已定义同名函数或别名。请检查 proxygo、unproxygo、pg 和 upg。" ;;
    legacy\ *)
      range=${range#legacy }
      # Legacy blocks carried no device ID. Require the original operation
      # record and an exact match of the old six exports, not just a host ID.
      record="$HOME/.proxygo/operations/$legacy_operation.json"
      first_byte=$((${range% *} + 1))
      last_byte=$((${range#* } - 1))
      if [ -z "$legacy_operation" ] || [ ! -f "$record" ] ||
         ! grep -Fq "\"version\":1,\"operation_id\":\"$legacy_operation\",\"target\":\"shell\"" "$record" ||
         { [ -n "$legacy_hash" ] && ! grep -Fq "\"after_hash\":\"$legacy_hash\"" "$record"; } ||
         [ "$(head -c "$last_byte" "$file" | tail -c "+$first_byte")" != "$legacy_block" ]; then
        reject "Shell 配置冲突：无法确认旧版配置的归属。请在原设备核对并移除，或复制环境变量到当前终端使用。"
      fi ;;
  esac
  if [ -n "$range" ]; then
    if [ "${range% *}" -gt 0 ]; then head -c "${range% *}" "$file" > "$tmp"; fi
    tail -c "+${range#* }" "$file" >> "$tmp"
  else
    cat "$file" > "$tmp"
  fi
}

check_unchanged() {
  latest=missing
  if [ -e "$file" ]; then latest=$(hash_file "$file"); fi
  if [ "$latest" != "$current" ]; then
    reject "操作期间 ${file} 已被修改，请重试"
  fi
}

write_file() {
  check_unchanged
  if [ -e "$file" ]; then cat "$tmp" > "$file"; else mv "$tmp" "$file"; fi
}
