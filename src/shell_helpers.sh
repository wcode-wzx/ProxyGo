# Shared by the apply and remove scripts sent to sh -s.
set -eu
umask 077

hash_file() {
  if command -v sha256sum >/dev/null 2>&1; then digest=$(sha256sum < "$1")
  elif command -v shasum >/dev/null 2>&1; then digest=$(shasum -a 256 < "$1")
  else digest=$(cksum < "$1"); fi
  printf '%s\n' "${digest%% *}"
}

strip_block() {
  tmp=$(mktemp "$file.proxygo.XXXXXX")
  trap 'rm -f "$tmp"' 0
  current=missing
  range=
  if [ ! -e "$file" ]; then return; fi
  current=$(hash_file "$file")
  # Validate all marker pairs, including nested blocks from another host.
  # Byte offsets let us copy unrelated lines, even a final line without a newline.
  if ! range=$(LC_ALL=C awk -v target="$marker" '
    /^# >>> proxygo:/ {
      if (open || $0 !~ /^# >>> proxygo:[a-zA-Z0-9_-]+ >>>$/) exit 1
      open = $3
      if (open == target) {
        if (++seen > 1) exit 1
        start = pos + 0
      }
    }
    { pos += length($0) + 1 }
    /^# <<< proxygo:/ {
      if (!open || $0 != "# <<< " open " <<<") exit 1
      if (open == target) print start, pos + 1
      open = ""
    }
    END { if (open) exit 1 }
  ' "$file"); then
    echo "无法安全处理 ${file}，请检查 ProxyGo 标记是否成对且唯一。原文件未修改，备份：$backup" >&2
    exit 1
  fi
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
    echo "操作期间 ${file} 已被修改，请重试" >&2
    exit 1
  fi
}

write_file() {
  check_unchanged
  if [ -e "$file" ]; then cat "$tmp" > "$file"; else mv "$tmp" "$file"; fi
}
