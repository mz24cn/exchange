package main

// 与 new-api 实际依赖的库 github.com/Calcium-Ion/go-epay@v0.0.6 做互操作验证：
// 用真实的库生成下单请求喂给本桥的验签，再用本桥生成的回调喂给真实的库验签。

import (
	"crypto/rand"
	"crypto/rsa"
	"crypto/x509"
	"encoding/base64"
	"net/url"
	"testing"
	"time"

	"github.com/Calcium-Ion/go-epay/epay"
)

func newKey(t *testing.T) *rsa.PrivateKey {
	t.Helper()
	key, err := rsa.GenerateKey(rand.Reader, 2048)
	if err != nil {
		t.Fatal(err)
	}
	return key
}

func pkcs8Base64(key *rsa.PrivateKey) string {
	der, err := x509.MarshalPKCS8PrivateKey(key)
	if err != nil {
		panic(err)
	}
	// 支付宝密钥工具输出的就是这种“无 PEM 头、分行的 Base64”
	return base64.StdEncoding.EncodeToString(der)
}

func pkixBase64(pub rsa.PublicKey) string {
	der, err := x509.MarshalPKIXPublicKey(&pub)
	if err != nil {
		panic(err)
	}
	return base64.StdEncoding.EncodeToString(der)
}

// 1) new-api 下单 → 本桥验签
func TestGoEpayRequestVerifiesInBridge(t *testing.T) {
	const key = "s3cr3t-merchant-key"
	client, err := epay.NewClient(&epay.Config{PartnerID: "10001", Key: key}, "https://pay.example.com")
	if err != nil {
		t.Fatal(err)
	}
	uri, params, err := client.Purchase(&epay.PurchaseArgs{
		Type:           "alipay",
		ServiceTradeNo: "USR1NOAbCdEf1764000000",
		Name:           "TUC10",
		Money:          "73.00",
		Device:         epay.PC,
		NotifyUrl:      mustURL("https://api.example.com/api/user/epay/notify"),
		ReturnUrl:      mustURL("https://api.example.com/usage-logs"),
	})
	if err != nil {
		t.Fatal(err)
	}
	if uri != "https://pay.example.com/submit.php" {
		t.Fatalf("unexpected MD5 submit uri: %s", uri)
	}
	if !EpayVerifyMD5(params, key) {
		t.Fatalf("bridge failed to verify go-epay MD5 request: %+v", params)
	}
	// 篡改金额必须验签失败
	tampered := copyParams(params)
	tampered["money"] = "0.01"
	if EpayVerifyMD5(tampered, key) {
		t.Fatal("tampered money still verified")
	}
}

// 2) 本桥回调 → new-api 库验签（MD5）
func TestBridgeCallbackVerifiesInGoEpayMD5(t *testing.T) {
	const key = "s3cr3t-merchant-key"
	client, err := epay.NewClient(&epay.Config{PartnerID: "10001", Key: key}, "https://pay.example.com")
	if err != nil {
		t.Fatal(err)
	}
	callback, err := EpayMD5Sign(map[string]string{
		"pid":          "10001",
		"out_trade_no": "USR1NOAbCdEf1764000000",
		"trade_no":     "2026113022001234567890",
		"trade_status": "TRADE_SUCCESS",
		"type":         "alipay",
		"name":         "TUC10",
		"money":        "73.00",
	}, key)
	if err != nil {
		t.Fatal(err)
	}
	info, err := client.Verify(callback)
	if err != nil {
		t.Fatal(err)
	}
	if !info.VerifyStatus {
		t.Fatalf("go-epay rejected bridge callback: %+v", callback)
	}
	if info.TradeStatus != epay.StatusTradeSuccess || info.ServiceTradeNo != "USR1NOAbCdEf1764000000" || info.Money != "73.00" {
		t.Fatalf("decoded mismatch: %+v", info)
	}
}

// 3) RSA 模式双向互操作（走 /api/pay/submit，带 timestamp）
func TestRSAInteropBothDirections(t *testing.T) {
	merchantKey := newKey(t) // new-api 侧的 EpayMerchantPrivateKey
	platformKey := newKey(t) // 本桥的 EPAY_PLATFORM_PRIVATE_KEY

	client, err := epay.NewClient(&epay.Config{
		PartnerID:          "10001",
		SignType:           epay.SignTypeRSA,
		MerchantPrivateKey: pkcs8Base64(merchantKey),
		PlatformPublicKey:  pkixBase64(platformKey.PublicKey),
	}, "https://pay.example.com/")
	if err != nil {
		t.Fatal(err)
	}
	uri, params, err := client.Purchase(&epay.PurchaseArgs{
		Type:           "alipay",
		ServiceTradeNo: "USR2NOXyZ1231764000000",
		Name:           "TUC50",
		Money:          "365.00",
		Device:         epay.PC,
		NotifyUrl:      mustURL("https://api.example.com/api/user/epay/notify"),
		ReturnUrl:      mustURL("https://api.example.com/usage-logs"),
	})
	if err != nil {
		t.Fatal(err)
	}
	if uri != "https://pay.example.com/api/pay/submit" {
		t.Fatalf("unexpected RSA submit uri: %s", uri)
	}
	if !EpayVerifyRSA(params, &merchantKey.PublicKey) {
		t.Fatalf("bridge failed to verify go-epay RSA request: %+v", params)
	}
	expired := copyParams(params)
	expired["timestamp"] = "1600000000"
	if EpayVerifyRSA(expired, &merchantKey.PublicKey) {
		t.Fatal("expired timestamp accepted")
	}

	callback, err := EpayRSASign(map[string]string{
		"pid":          "10001",
		"out_trade_no": "USR2NOXyZ1231764000000",
		"trade_no":     "2026113022009876543210",
		"trade_status": "TRADE_SUCCESS",
		"type":         "alipay",
		"name":         "TUC50",
		"money":        "365.00",
	}, platformKey)
	if err != nil {
		t.Fatal(err)
	}
	info, err := client.Verify(callback)
	if err != nil {
		t.Fatalf("go-epay rejected bridge RSA callback: %v", err)
	}
	if !info.VerifyStatus {
		t.Fatalf("go-epay RSA verify false: %+v", callback)
	}
	// 本桥的密钥解析也要能吃 new-api 表单里那种 Base64 密钥
	if _, err := parseRSAPrivateKey(pkcs8Base64(merchantKey)); err != nil {
		t.Fatalf("parseRSAPrivateKey base64 PKCS#8: %v", err)
	}
	if _, err := parseRSAPublicKey(pkixBase64(platformKey.PublicKey)); err != nil {
		t.Fatalf("parseRSAPublicKey base64 PKIX: %v", err)
	}
}

// 4) 支付宝通知验签 + 金额归一
func TestAlipayNotifySignature(t *testing.T) {
	appKey := newKey(t)
	params := map[string]string{
		"app_id":       "2021000000000000",
		"trade_no":     "2026113022001234567890",
		"out_trade_no": "USR1NOAbCdEf1764000000",
		"out_biz_no":   "",
		"total_amount": "73.00",
		"seller_id":    "2088000000000000",
		"trade_status": "TRADE_SUCCESS",
		"sign_type":    "RSA2",
	}
	signed, err := alipaySignedParams(params, appKey)
	if err != nil {
		t.Fatal(err)
	}
	if err := AlipayVerifyNotify(signed, pkixBase64(appKey.PublicKey)); err != nil {
		t.Fatalf("valid alipay notify rejected: %v", err)
	}
	bad := copyParams(signed)
	bad["total_amount"] = "0.01"
	if err := AlipayVerifyNotify(bad, pkixBase64(appKey.PublicKey)); err == nil {
		t.Fatal("tampered alipay notify accepted")
	}
	if normalizeMoney("9.9") != "9.90" || normalizeMoney("9") != "9.00" || normalizeMoney("9.99") != "9.99" {
		t.Fatalf("money normalize wrong: %q %q %q", normalizeMoney("9.9"), normalizeMoney("9"), normalizeMoney("9.99"))
	}
	_ = time.Now()
}

func mustURL(raw string) *url.URL {
	u, err := url.Parse(raw)
	if err != nil {
		panic(err)
	}
	return u
}
