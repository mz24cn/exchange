package main

// 支付宝「电脑网站支付」（alipay.trade.page.pay）侧：
//   - 组装公共参数 + biz_content，RSA2 签名，输出一个自动提交的表单（官方推荐 POST）；
//   - 验签异步通知（RSA2：剔除 sign / sign_type，按参数名升序拼接后验 RSA-SHA256）。

import (
	"crypto/rsa"
	"encoding/json"
	"fmt"
	"net/url"
	"sort"
	"strings"
	"time"
)

type AlipayConfig struct {
	AppID      string
	PrivateKey string // 应用私钥（PKCS#8 PEM 或支付宝密钥工具输出的纯 Base64）
	PublicKey  string // 支付宝公钥（用于验签异步通知）
	Gateway    string
}

const alipayGateway = "https://openapi.alipay.com/gateway.do"

type alipayBizContent struct {
	OutTradeNo     string `json:"out_trade_no"`
	TotalAmount    string `json:"total_amount"`
	Subject        string `json:"subject"`
	ProductCode    string `json:"product_code"`
	TimeoutExpress string `json:"timeout_express,omitempty"`
}

// alipaySignContent：剔除 sign 与空值，按参数名升序 k=v& 拼接（不做 URL 编码）。
func alipaySignContent(params map[string]string) string {
	keys := make([]string, 0, len(params))
	for k, v := range params {
		if k == "sign" || v == "" {
			continue
		}
		keys = append(keys, k)
	}
	sort.Strings(keys)
	pairs := make([]string, 0, len(keys))
	for _, k := range keys {
		pairs = append(pairs, k+"="+params[k])
	}
	return strings.Join(pairs, "&")
}

func alipaySignedParams(params map[string]string, priv *rsa.PrivateKey) (map[string]string, error) {
	sig, err := rsaSignSHA256(priv, alipaySignContent(params))
	if err != nil {
		return nil, err
	}
	out := copyParams(params)
	out["sign"] = sig
	return out, nil
}

// AlipayPagePayForm 生成自动提交到 gateway.do 的 HTML 表单。
func AlipayPagePayForm(cfg AlipayConfig, priv *rsa.PrivateKey, outTradeNo, money, subject, notifyURL, returnURL string) (string, error) {
	biz, err := json.Marshal(alipayBizContent{
		OutTradeNo:     outTradeNo,
		TotalAmount:    money,
		Subject:        subject,
		ProductCode:    "FAST_INSTANT_TRADE_PAY",
		TimeoutExpress: "30m",
	})
	if err != nil {
		return "", err
	}
	params := map[string]string{
		"app_id":      cfg.AppID,
		"method":      "alipay.trade.page.pay",
		"format":      "JSON",
		"charset":     "utf-8",
		"sign_type":   "RSA2",
		"timestamp":   time.Now().Format("2006-01-02 15:04:05"),
		"version":     "1.0",
		"notify_url":  notifyURL,
		"return_url":  returnURL,
		"biz_content": string(biz),
	}
	signed, err := alipaySignedParams(params, priv)
	if err != nil {
		return "", err
	}
	gateway := cfg.Gateway
	if gateway == "" {
		gateway = alipayGateway
	}
	return renderAutoForm(gateway, signed), nil
}

// renderAutoForm 手写渲染，避免 html/template 对 URL/签名做转义造成歧义（所有值已 HTML 转义）。
func renderAutoForm(action string, fields map[string]string) string {
	var b strings.Builder
	b.WriteString("<!doctype html>\n<html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><title>正在跳转到支付宝…</title></head>\n")
	b.WriteString("<body style=\"font-family:system-ui;padding:2rem\"><p>正在跳转到支付宝收银台…</p>\n")
	b.WriteString("<form id=\"pay\" method=\"POST\" action=\"" + htmlEscape(action) + "\" accept-charset=\"utf-8\">\n")
	keys := make([]string, 0, len(fields))
	for k := range fields {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	for _, k := range keys {
		b.WriteString(fmt.Sprintf("<input type=\"hidden\" name=\"%s\" value=\"%s\">\n", htmlEscape(k), htmlEscape(fields[k])))
	}
	b.WriteString("</form>\n<script>document.getElementById('pay').submit();</script>\n</body></html>")
	return b.String()
}

func htmlEscape(s string) string {
	r := strings.NewReplacer("&", "&amp;", "<", "&lt;", ">", "&gt;", "\"", "&quot;", "'", "&#39;")
	return r.Replace(s)
}

// AlipayVerifyNotify 校验异步通知签名（支付宝公钥，RSA2）。
func AlipayVerifyNotify(params map[string]string, publicKey string) error {
	pub, err := parseRSAPublicKey(publicKey)
	if err != nil {
		return fmt.Errorf("alipay public key: %w", err)
	}
	if strings.ToUpper(params["sign_type"]) != "RSA2" {
		return fmt.Errorf("alipay notify: unexpected sign_type %q", params["sign_type"])
	}
	sig := strings.TrimSpace(params["sign"])
	if sig == "" {
		return fmt.Errorf("alipay notify: missing sign")
	}
	if !rsaVerifySHA256(pub, alipaySignContent(params), sig) {
		return fmt.Errorf("alipay notify: signature mismatch")
	}
	return nil
}

func mustHTTPBase(raw string) (string, error) {
	raw = strings.TrimRight(strings.TrimSpace(raw), "/")
	u, err := url.Parse(raw)
	if err != nil {
		return "", fmt.Errorf("PUBLIC_BASE invalid: %w", err)
	}
	if u.Scheme != "http" && u.Scheme != "https" {
		return "", fmt.Errorf("PUBLIC_BASE must be http/https, got %q", raw)
	}
	if u.Path != "" && u.Path != "/" {
		return "", fmt.Errorf("PUBLIC_BASE must not contain a path, got %q", raw)
	}
	return raw, nil
}
