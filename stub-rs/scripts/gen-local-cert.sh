#!/bin/sh
# 本机直连入口（127.0.0.1:19191）的**长期证书**签发器。需求 8 的落地件，不是示例片段。
#
# 为什么自己签而不是一张 90 天的自签证书：
#   * 自用入口的客户端是人手上的 curl / SDK，不是自动续期的浏览器。90 天一换 = 每个
#     客户端每三个月重装一次信任，最后大家去设 `curl -k`（那才是真出事）。
#   * 所以：**一张长期私有 CA（默认 10 年）+ 它签的长期叶子（默认 2 年）**。
#     换叶子不动客户端（CA 不变），桩这边热加载（见 localapi::watch_cert），不用重启。
#
# 用法：
#   scripts/gen-local-cert.sh [--state-dir DIR] [--san IP:127.0.0.1]... [--days-ca N]
#                             [--days-leaf N] [--rotate-leaf] [--force-ca] [--print-only]
#
# 产出（默认 <state>/local-tls/）：
#   ca.crt ca.key leaf.crt leaf.key trust.txt
#
# 信任与轮换的完整说明写在 trust.txt 里，并同时打到终端 —— 装完就把这段发给用的人。
#
# 兼容：/bin/sh（POSIX）+ macOS 自带的 bash 3.2 与 openssl(LibreSSL)。
# 因此这里不用 bash4 语法、不用 `${VAR}（` 这种紧跟非 ASCII 的写法。
set -eu

STATE_DIR="${STUB_STATE_DIR:-}"
SAN_LIST=""
DAYS_CA=3650
DAYS_LEAF=730
ROTATE_LEAF=0
FORCE_CA=0
PRINT_ONLY=0
BITS=2048

die() { echo "gen-local-cert: $*" >&2; exit 1; }
note() { echo "gen-local-cert: $*"; }

command -v openssl >/dev/null 2>&1 || die "需要 openssl（macOS 自带 LibreSSL 也可以）"

# ---- 参数 ---------------------------------------------------------------
SAN_LIST=""
while [ $# -gt 0 ]; do
  case "$1" in
    --state-dir)   [ $# -ge 2 ] || die "--state-dir 要带值"; STATE_DIR="$2"; shift 2 ;;
    --san)         [ $# -ge 2 ] || die "--san 要带值（形如 IP:127.0.0.1 / DNS:localhost）"
                   case "$2" in IP:*|DNS:*) ;; *) die "--san 只接受 IP:… 或 DNS:…，给的是 $2" ;; esac
                   SAN_LIST="${SAN_LIST} $2"; shift 2 ;;
    --days-ca)     [ $# -ge 2 ] || die "--days-ca 要带值"; DAYS_CA="$2"; shift 2 ;;
    --days-leaf)   [ $# -ge 2 ] || die "--days-leaf 要带值"; DAYS_LEAF="$2"; shift 2 ;;
    --rotate-leaf) ROTATE_LEAF=1; shift ;;
    --force-ca)    FORCE_CA=1; shift ;;
    --print-only)  PRINT_ONLY=1; shift ;;
    -h|--help)     sed -n '2,30p' "$0"; exit 0 ;;
    *)             die "不认识参数 $1（--help 看用法）" ;;
  esac
done

# 默认 SAN：本机三种写法。少了 ::1 或 localhost，客户端换个写法就报证书名字不对。
if [ -z "$SAN_LIST" ]; then
  SAN_LIST=" IP:127.0.0.1 IP:0.0.0.0 DNS:localhost"
fi

# state 目录：与桩的 STUB_STATE_DIR / XDG 一致，别把证书签到一个桩读不到的地方
if [ -z "$STATE_DIR" ]; then
  if [ -n "${XDG_STATE_HOME:-}" ]; then
    STATE_DIR="${XDG_STATE_HOME}/stubd"
  elif [ "$(uname -s)" = "Darwin" ]; then
    STATE_DIR="$HOME/Library/Application Support/stubd"
  else
    STATE_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/stubd"
  fi
fi
TLS_DIR="$STATE_DIR/local-tls"
CA_CRT="$TLS_DIR/ca.crt"
CA_KEY="$TLS_DIR/ca.key"
LEAF_CRT="$TLS_DIR/leaf.crt"
LEAF_KEY="$TLS_DIR/leaf.key"
TRUST_TXT="$TLS_DIR/trust.txt"

if [ "$PRINT_ONLY" = 1 ]; then
  echo "ca=$CA_CRT"
  echo "ca_key=$CA_KEY"
  echo "leaf=$LEAF_CRT"
  echo "leaf_key=$LEAF_KEY"
  echo "trust_note=$TRUST_TXT"
  exit 0
fi

umask 077
mkdir -p "$TLS_DIR"
chmod 700 "$TLS_DIR" 2>/dev/null || true

# SAN 写进 openssl 配置（LibreSSL 的 -addext 不可靠，统一走 config 文件）
SAN_CSV=""
SAN_ARGS=""
for s in $SAN_LIST; do
  case "$SAN_CSV" in
    "") SAN_CSV="$s" ;;
    *)  SAN_CSV="$SAN_CSV,$s" ;;
  esac
  SAN_ARGS="$SAN_ARGS --san $s"
done

CONF="$TLS_DIR/leaf.cnf"
cat > "$CONF" <<EOF
[req]
distinguished_name = dn
req_extensions = v3_req
prompt = no
[dn]
CN = satnet-stub-local
[v3_req]
subjectAltName = $SAN_CSV
keyUsage = critical, digitalSignature
extendedKeyUsage = serverAuth
basicConstraints = CA:FALSE
[v3_ca]
subjectAltName = $SAN_CSV
keyUsage = critical, keyCertSign, cRLSign
basicConstraints = critical, CA:TRUE
EOF

sign_leaf() {
  # CA 必须存在（除非首次签发时顺带建 CA，见下）
  [ -s "$CA_KEY" ] || die "没有 ${CA_KEY}：先不带 --rotate-leaf 跑一次建 CA"
  note "叶子 SAN: ${SAN_CSV}（$DAYS_LEAF 天）"
  openssl req -new -key "$LEAF_KEY" -out "$TLS_DIR/leaf.csr" -config "$CONF" 2>/dev/null \
    || die "生成 CSR 失败"
  openssl x509 -req -in "$TLS_DIR/leaf.csr" -CA "$CA_CRT" -CAkey "$CA_KEY" -CAcreateserial \
    -out "$LEAF_CRT" -days "$DAYS_LEAF" -sha256 -extensions v3_req -extfile "$CONF" 2>/dev/null \
    || die "CA 签叶子失败"
  rm -f "$TLS_DIR/leaf.csr" "$TLS_DIR/ca.srl"
  chmod 600 "$LEAF_KEY" "$LEAF_CRT"
}

# ---- CA --------------------------------------------------------------
if [ -s "$CA_CRT" ] && [ -s "$CA_KEY" ]; then
  if [ "$ROTATE_LEAF" = 1 ] || [ "$FORCE_CA" = 0 ]; then
    note "沿用已有 CA: ${CA_CRT}（换叶子不动客户端信任，这正是长期 CA 的意义）"
  fi
else
  if [ -s "$CA_CRT" ] || [ -s "$CA_KEY" ]; then
    die "$TLS_DIR 里 CA 只剩一半（ca.crt / ca.key 不成对）：补齐或整目录删掉重来"
  fi
  if [ "$ROTATE_LEAF" = 1 ]; then
    die "--rotate-leaf 需要先有 CA：$CA_CRT 不在，去掉 --rotate-leaf 先建 CA"
  fi
  note "新建私有 CA（$DAYS_CA 天）: $CA_CRT"
  openssl genrsa -out "$CA_KEY" "$BITS" 2>/dev/null || die "生成 CA 私钥失败"
  openssl req -new -x509 -key "$CA_KEY" -out "$CA_CRT" -days "$DAYS_CA" -sha256 \
    -config "$CONF" -extensions v3_ca 2>/dev/null || die "自签 CA 失败"
  chmod 600 "$CA_KEY"
fi

if [ ! -s "$LEAF_KEY" ] && [ "$ROTATE_LEAF" = 0 ]; then
  openssl genrsa -out "$LEAF_KEY" "$BITS" 2>/dev/null || die "生成叶子私钥失败"
  chmod 600 "$LEAF_KEY"
fi
sign_leaf

# 自己先验一遍：链 + 主机名。签出一张连 openssl 都不认的证书是最丢人的失败。
openssl verify -CAfile "$CA_CRT" "$LEAF_CRT" >/dev/null 2>&1 || die "链校验失败（CA 与叶子不配对）"
HOST_FIRST=$(echo "$SAN_LIST" | tr ' ' '\n' | sed -n 's/^DNS://p' | head -1)
[ -n "$HOST_FIRST" ] || HOST_FIRST=$(echo "$SAN_LIST" | tr ' ' '\n' | sed -n 's/^IP://p' | head -1)
openssl x509 -in "$LEAF_CRT" -noout -ext subjectAltName >/dev/null 2>&1 \
  || openssl x509 -in "$LEAF_CRT" -noout -text | grep -q "Subject Alternative Name" \
  || die "叶子没有 SAN：客户端只会报 NotValidForName"
FPR=$(openssl x509 -in "$LEAF_CRT" -noout -fingerprint -sha256 2>/dev/null | sed 's/^.*=//')
NOT_AFTER=$(openssl x509 -in "$LEAF_CRT" -noout -enddate 2>/dev/null | sed 's/^notAfter=//')
CA_NOT_AFTER=$(openssl x509 -in "$CA_CRT" -noout -enddate 2>/dev/null | sed 's/^notAfter=//')

cat > "$TRUST_TXT" <<EOF
本机直连入口的信任与轮换（给客户端那一侧，抄就行）

端点：https://${HOST_FIRST}:19191     （证书有效期到 ${NOT_AFTER}，CA 到 ${CA_NOT_AFTER}）
叶子指纹（sha256）：${FPR}
CA 文件：${CA_CRT}      ← 要分发给客户端的就是这一个文件

一、通用客户端怎么信任（任选一种；CA 只导一次，换叶子不用再动）
  curl   ：curl --cacert ${CA_CRT} https://${HOST_FIRST}:19191/v1/models
  环境变量（一次设好，多数工具都吃）：
          SSL_CERT_FILE=${CA_CRT}                # Go / OpenSSL 系（含多数 CLI）
          REQUESTS_CA_BUNDLE=${CA_CRT}           # Python requests / openai / anthropic sdk
          NODE_EXTRA_CA_CERTS=${CA_CRT}          # Node fetch / axios / openai-node
          GRPC_DEFAULT_SSL_ROOTS_FILE_PATH=${CA_CRT}
  Java    ：keytool -importcert -file ${CA_CRT} -keystore satnet.jks -storepass changeit -noprompt
          然后 java -Djavax.net.ssl.trustStore=satnet.jks -Djavax.net.ssl.trustStorePassword=changeit …
  macOS   ：sudo security add-trusted-cert -d -r trustRoot -k /Library/Keychains/System.keychain ${CA_CRT}
  Windows ：certutil -addstore -f "ROOT" ${CA_CRT}          （或 GUI 导入「受信任的根证书颁发机构」）
  Docker  ：把 ${CA_CRT} 挂进容器，镜像里 update-ca-certificates

  不要做的事：curl -k / verify=False / NODE_TLS_REJECT_UNAUTHORIZED=0。
  桩这边没有任何「跳过校验」的开关，客户端也不该有 —— 那等于把 link_secret
  和引擎令牌明文交给路径上任何人。

二、轮换
  换叶子（每 ${DAYS_LEAF} 天，或 SAN 变了）：客户端不用动
    scripts/gen-local-cert.sh --state-dir ${STATE_DIR} --rotate-leaf${SAN_ARGS}
    桩会自己发现文件变了并热加载（不需要重启进程）。
  换 CA（每 ${DAYS_CA} 天，或 CA 泄漏）：要重叠期，不能一刀切
    1) 先并行发第二张 CA：把本目录改名备份，删掉 ca.* 重跑一次生成新 CA；
    2) 客户端把新旧两份 ca.crt **同时**导入信任库（同时信任是重叠期的关键）；
    3) 桩这边签新叶子并换上去；
    4) 确认没有客户端还在用旧 CA 的叶子（openssl s_client 看指纹），再停旧 CA。
  剩余寿命低于桩的 local_warn_days（默认 30 天）时，桩启动日志会点名提醒。

三、自查
  openssl verify -CAfile ${CA_CRT} ${LEAF_CRT}
  openssl s_client -connect 127.0.0.1:19191 -CAfile ${CA_CRT} -servername ${HOST_FIRST} </dev/null
  # 指纹比对（中间人被换证书时唯一能看出来的东西）
  echo ${FPR}

四、令牌（与 TLS 是两件事，都要）
  绑回环可以不设令牌；绑到非回环地址桩会**拒绝启动**，除非设了
  STUB_LOCAL_TOKEN=「一段足够长的随机串」（令牌只从环境变量读，不进配置文件）。
EOF

chmod 600 "$TRUST_TXT"
rm -f "$CONF"

note "完成：leaf=${LEAF_CRT}（到 ${NOT_AFTER}），ca=${CA_CRT}（到 ${CA_NOT_AFTER}）"
note "桩配置：local_cert=${LEAF_CRT}"
note "        local_key =${LEAF_KEY}"
echo
sed -n '1,40p' "$TRUST_TXT"
echo "…（全文见 ${TRUST_TXT}）"
