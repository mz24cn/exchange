#!/usr/bin/env bash
# 生成 Epay 侧密钥：MD5 共享密钥 + 平台密钥对(本桥) + 商户密钥对(new-api)
set -euo pipefail
OUT=${1:-./keys}
mkdir -p "$OUT" && chmod 700 "$OUT"

openssl genrsa -out "$OUT/platform_private_key.pem" 2048 2>/dev/null
openssl pkcs8 -topk8 -nocrypt -in "$OUT/platform_private_key.pem" -out "$OUT/platform_private_key.pem"
openssl rsa -in "$OUT/platform_private_key.pem" -pubout -out "$OUT/platform_public_key.pem" 2>/dev/null

openssl genrsa -out "$OUT/merchant_private_key.pem" 2048 2>/dev/null
openssl pkcs8 -topk8 -nocrypt -in "$OUT/merchant_private_key.pem" -out "$OUT/merchant_private_key.pem"
openssl rsa -in "$OUT/merchant_private_key.pem" -pubout -out "$OUT/merchant_public_key.pem" 2>/dev/null

head -c 32 /dev/urandom | base64 | tr -d '+/=\n' > "$OUT/epay_md5_key"
chmod 600 "$OUT"/*

cat <<EOF
已生成到 $OUT/

  epay_md5_key               MD5 共享密钥        → new-api「Epay 密钥」+ 本桥 EPAY_KEY
  platform_private_key.pem   本桥(平台)私钥      → 本桥 EPAY_PLATFORM_PRIVATE_KEY_FILE
  platform_public_key.pem    平台公钥            → new-api「平台公钥」
  merchant_private_key.pem   商户(new-api)私钥   → new-api「商户私钥」
  merchant_public_key.pem    商户公钥            → 本桥 EPAY_MERCHANT_PUBLIC_KEY_FILE

提示：new-api 里「商户私钥 / 平台公钥」是它自己那一对 + 本桥的公钥，
      本桥里「平台私钥 / 商户公钥」是它自己那一对 + new-api 的公钥，方向相反。
EOF
