package main

// Epay（易支付）协议侧：签名 / 验签。
//
// 规则严格对齐 new-api 使用的 github.com/Calcium-Ion/go-epay@v0.0.6：
//   - 待签名字符串：剔除 sign、sign_type，剔除空值（RSA 侧连“纯空白”也算空），
//     按参数名 ASCII 升序拼接 k1=v1&k2=v2...，**不做 URL 编码**；
//   - MD5：md5(待签名串 + 商户 key)，小写 hex；
//   - RSA：SHA256WithRSA(content) → base64，并携带 timestamp，
//     接收方要求 |now - timestamp| <= 5 分钟（go-epay TimestampTolerance）。

import (
	"crypto/md5"
	"crypto/rand"
	"crypto/rsa"
	"crypto/subtle"
	"encoding/hex"
	"errors"
	"fmt"
	"net/url"
	"sort"
	"strconv"
	"strings"
	"time"
)

var errInvalidParams = errors.New("epay: invalid signing parameters")

const rsaTimestampTolerance = 5 * time.Minute

// signContent 生成待签名串。dropBlank 对应 RSA（纯空白值视为空）。
func signContent(params map[string]string, dropBlank bool) (string, error) {
	if params == nil {
		return "", fmt.Errorf("%w: nil parameter map", errInvalidParams)
	}
	keys := make([]string, 0, len(params))
	for k, v := range params {
		if k == "sign" || k == "sign_type" {
			continue
		}
		if v == "" || (dropBlank && strings.Trim(v, " \t\n\r\x00\x0b") == "") {
			continue
		}
		if k == "" || strings.ContainsAny(k, "&=") {
			return "", fmt.Errorf("%w: invalid parameter name %q", errInvalidParams, k)
		}
		if strings.Contains(v, "&") {
			return "", fmt.Errorf("%w: parameter %q contains '&' in its value", errInvalidParams, k)
		}
		keys = append(keys, k)
	}
	sort.Strings(keys)
	var b strings.Builder
	for i, k := range keys {
		if i > 0 {
			b.WriteByte('&')
		}
		b.WriteString(k)
		b.WriteByte('=')
		b.WriteString(params[k])
	}
	return b.String(), nil
}

func md5Sign(content, key string) string {
	sum := md5.Sum([]byte(content + key))
	return hex.EncodeToString(sum[:])
}

// EpayMD5Sign 给参数集加 sign / sign_type（MD5 模式），不修改入参。
func EpayMD5Sign(params map[string]string, key string) (map[string]string, error) {
	content, err := signContent(params, false)
	if err != nil {
		return nil, err
	}
	out := copyParams(params)
	out["sign"] = md5Sign(content, key)
	out["sign_type"] = "MD5"
	return out, nil
}

// EpayRSASign 用平台私钥签名，并写入 timestamp / sign_type=RSA。
func EpayRSASign(params map[string]string, priv *rsa.PrivateKey) (map[string]string, error) {
	out := copyParams(params)
	if out["timestamp"] == "" {
		out["timestamp"] = strconv.FormatInt(time.Now().Unix(), 10)
	}
	content, err := signContent(out, true)
	if err != nil {
		return nil, err
	}
	sig, err := rsaSignSHA256(priv, content)
	if err != nil {
		return nil, err
	}
	out["sign"] = sig
	out["sign_type"] = "RSA"
	return out, nil
}

func EpayVerifyMD5(params map[string]string, key string) bool {
	content, err := signContent(params, false)
	if err != nil {
		return false
	}
	return subtle.ConstantTimeCompare([]byte(params["sign"]), []byte(md5Sign(content, key))) == 1
}

// EpayVerifyRSA 用商户公钥验签并检查 timestamp 窗口。
func EpayVerifyRSA(params map[string]string, pub *rsa.PublicKey) bool {
	content, err := signContent(params, true)
	if err != nil {
		return false
	}
	if !rsaVerifySHA256(pub, content, params["sign"]) {
		return false
	}
	ts, err := strconv.ParseInt(params["timestamp"], 10, 64)
	if err != nil {
		return false
	}
	skew := time.Now().Unix() - ts
	return skew <= int64(rsaTimestampTolerance/time.Second) && skew >= -int64(rsaTimestampTolerance/time.Second)
}

func copyParams(in map[string]string) map[string]string {
	out := make(map[string]string, len(in)+4)
	for k, v := range in {
		out[k] = v
	}
	return out
}

// encodeQuery 用于把回调参数拼到 notify_url 上（GET）。
func encodeQuery(params map[string]string) string {
	vals := url.Values{}
	for k, v := range params {
		vals.Set(k, v)
	}
	return vals.Encode()
}

func randomHex(n int) string {
	buf := make([]byte, n)
	if _, err := rand.Read(buf); err != nil {
		return strconv.FormatInt(time.Now().UnixNano(), 36)
	}
	return hex.EncodeToString(buf)
}
