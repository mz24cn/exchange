package main

// 端到端回环测试（不联网、不碰支付宝生产）：
//   go-epay(new-api 用的同一个库) ──下单──► 本桥 HTTP 服务 ──生成──► 支付宝表单(本地假网关解析校验)
//                                            ▲                                   │
//                                            └──Epay 回调(new-api 侧用 go-epay 验签)──┘
// 覆盖：验签、金额一致性、幂等（支付宝重复推送只回调一次）、篡改拒付。

import (
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"regexp"
	"strings"
	"testing"

	"github.com/Calcium-Ion/go-epay/epay"
)

type harness struct {
	t              *testing.T
	bridge         *httptest.Server
	newAPI         *httptest.Server
	notifyCalls    int
	notifyParams   []map[string]string
	newAPIClient   *epay.Client
	bridgeInstance *server
}

const (
	testPID    = "10001"
	testMD5Key = "unit-test-md5-key"
	testAppID  = "2021000000000000"
)

func newHarness(t *testing.T) *harness {
	t.Helper()
	h := &harness{t: t}
	appPriv := newKey(t)

	// 假 new-api：用 go-epay 真实验签，成功回 "success"
	h.newAPI = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/api/user/epay/notify" {
			http.NotFound(w, r)
			return
		}
		params := map[string]string{}
		for k, v := range r.URL.Query() {
			params[k] = v[0]
		}
		h.notifyParams = append(h.notifyParams, params)
		client, err := epay.NewClient(&epay.Config{PartnerID: testPID, Key: testMD5Key}, h.bridgeInstance.cfg.PublicBase)
		if err != nil {
			h.t.Fatalf("new-api epay client: %v", err)
		}
		info, err := client.Verify(params)
		if err != nil || !info.VerifyStatus || info.TradeStatus != epay.StatusTradeSuccess {
			_, _ = w.Write([]byte("fail"))
			return
		}
		h.notifyCalls++
		_, _ = w.Write([]byte("success"))
	}))

	// 桥
	store, err := NewStore(t.TempDir() + "/orders.json")
	if err != nil {
		t.Fatal(err)
	}
	h.bridgeInstance = &server{cfg: &Config{
		PID:          testPID,
		MD5Key:       testMD5Key,
		SignType:     "MD5",
		AllowedTypes: map[string]bool{"alipay": true},
		SubjectFmt:   "API充值-{name}",
		HTTPClient:   http.DefaultClient,
		Alipay: AlipayConfig{
			AppID:      testAppID,
			PrivateKey: pkcs8Base64(appPriv),
			PublicKey:  pkixBase64(appPriv.PublicKey),
		},
		AlipayPriv: appPriv,
	}, store: store}
	h.bridge = httptest.NewServer(h.bridgeInstance.handler())
	h.bridgeInstance.cfg.PublicBase = h.bridge.URL
	h.bridgeInstance.cfg.Alipay.Gateway = "https://openapi.alipay.example.invalid/gateway.do"
	return h
}

var inputRe = regexp.MustCompile(`name="([^"]+)" value="([^"]*)"`)

func htmlUnescape(s string) string {
	r := strings.NewReplacer("&amp;", "&", "&lt;", "<", "&gt;", ">", "&quot;", "\"", "&#39;", "'")
	return r.Replace(s)
}

func (h *harness) submit(money string) (map[string]string, string) {
	h.t.Helper()
	client, err := epay.NewClient(&epay.Config{PartnerID: testPID, Key: testMD5Key}, h.bridge.URL)
	if err != nil {
		h.t.Fatal(err)
	}
	uri, params, err := client.Purchase(&epay.PurchaseArgs{
		Type:           "alipay",
		ServiceTradeNo: "USR7NOAbCdEf1764000000",
		Name:           "TUC10",
		Money:          money,
		Device:         epay.PC,
		NotifyUrl:      mustURL(h.newAPI.URL + "/api/user/epay/notify"),
		ReturnUrl:      mustURL(h.newAPI.URL + "/usage-logs"),
	})
	if err != nil {
		h.t.Fatal(err)
	}
	resp, err := http.PostForm(uri, url.Values(toValues(params)))
	if err != nil {
		h.t.Fatal(err)
	}
	defer resp.Body.Close()
	body, _ := io.ReadAll(resp.Body)
	if resp.StatusCode != http.StatusOK {
		h.t.Fatalf("submit failed: HTTP %d %s", resp.StatusCode, strings.TrimSpace(string(body)))
	}
	return params, string(body)
}

func toValues(params map[string]string) map[string][]string {
	out := map[string][]string{}
	for k, v := range params {
		out[k] = []string{v}
	}
	return out
}

// 模拟支付宝异步通知
func (h *harness) alipayNotifySigned(outTradeNo, total string) string {
	h.t.Helper()
	priv, err := parseRSAPrivateKey(h.bridgeInstance.cfg.Alipay.PrivateKey)
	if err != nil {
		h.t.Fatal(err)
	}
	params := map[string]string{
		"app_id":       testAppID,
		"out_trade_no": outTradeNo,
		"trade_no":     "202611302200" + fmt.Sprint(len(outTradeNo)),
		"total_amount": total,
		"seller_id":    "2088000000000000",
		"trade_status": "TRADE_SUCCESS",
		"sign_type":    "RSA2",
	}
	signed, err := alipaySignedParams(params, priv)
	if err != nil {
		h.t.Fatal(err)
	}
	resp, err := http.PostForm(h.bridge.URL+"/alipay/notify", url.Values(toValues(signed)))
	if err != nil {
		h.t.Fatal(err)
	}
	defer resp.Body.Close()
	body, _ := io.ReadAll(resp.Body)
	return strings.TrimSpace(string(body))
}

func TestEndToEndTopUpLoop(t *testing.T) {
	h := newHarness(t)
	defer h.bridge.Close()
	defer h.newAPI.Close()

	orderParams, form := h.submit("73.00")
	fields := map[string]string{}
	for _, m := range inputRe.FindAllStringSubmatch(form, -1) {
		fields[m[1]] = htmlUnescape(m[2])
	}
	if !strings.Contains(fields["biz_content"], `"total_amount":"73.00"`) {
		t.Fatalf("alipay biz_content wrong: %s", fields["biz_content"])
	}
	if !strings.Contains(fields["biz_content"], `"out_trade_no":"`+orderParams["out_trade_no"]+`"`) {
		t.Fatalf("alipay biz_content out_trade_no wrong: %s", fields["biz_content"])
	}
	if fields["notify_url"] != h.bridge.URL+"/alipay/notify" {
		t.Fatalf("alipay notify_url wrong: %s", fields["notify_url"])
	}
	// 用支付宝应用公钥验证表单签名（支付宝侧的行为）
	pub, err := parseRSAPublicKey(h.bridgeInstance.cfg.Alipay.PublicKey)
	if err != nil {
		t.Fatal(err)
	}
	if !rsaVerifySHA256(pub, alipaySignContent(fields), fields["sign"]) {
		t.Fatalf("alipay form signature invalid: %v", fields)
	}

	// 支付宝推送 → 桥回调 new-api
	if got := h.alipayNotifySigned(orderParams["out_trade_no"], "73.00"); got != "success" {
		t.Fatalf("notify reply = %q, want success", got)
	}
	// 支付宝会重试：必须幂等，只回调 new-api 一次
	for i := 0; i < 3; i++ {
		if got := h.alipayNotifySigned(orderParams["out_trade_no"], "73.00"); got != "success" {
			t.Fatalf("duplicate notify reply = %q", got)
		}
	}
	if h.notifyCalls != 1 {
		t.Fatalf("new-api callback count = %d, want 1", h.notifyCalls)
	}
	last := h.notifyParams[len(h.notifyParams)-1]
	if last["out_trade_no"] != orderParams["out_trade_no"] || last["money"] != "73.00" || last["trade_status"] != "TRADE_SUCCESS" {
		t.Fatalf("callback params wrong: %v", last)
	}
	if o, ok := h.bridgeInstance.store.Get(orderParams["out_trade_no"]); !ok || o.Status != StatusCredited {
		t.Fatalf("order not credited: %+v", o)
	}

	// 金额被改 → 必须拒付，且不得再次回调
	if got := h.alipayNotifySigned(orderParams["out_trade_no"], "0.01"); got != "failure" {
		t.Fatalf("tampered amount accepted: %q", got)
	}
	if h.notifyCalls != 1 {
		t.Fatalf("tampered notify triggered callback: count=%d", h.notifyCalls)
	}

	// 伪造下单（错误密钥）→ 403
	bad, err := epay.NewClient(&epay.Config{PartnerID: testPID, Key: "wrong-key"}, h.bridge.URL)
	if err != nil {
		t.Fatal(err)
	}
	uri, params, err := bad.Purchase(&epay.PurchaseArgs{
		Type: "alipay", ServiceTradeNo: "USR8NOAbCdEf1764000001", Name: "TUC10", Money: "73.00",
		Device: epay.PC, NotifyUrl: mustURL(h.newAPI.URL + "/api/user/epay/notify"), ReturnUrl: mustURL(h.newAPI.URL),
	})
	if err != nil {
		t.Fatal(err)
	}
	resp, err := http.PostForm(uri, url.Values(toValues(params)))
	if err != nil {
		t.Fatal(err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusForbidden {
		t.Fatalf("forged submit status = %d, want 403", resp.StatusCode)
	}
}
