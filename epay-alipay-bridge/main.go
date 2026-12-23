// epay-alipay-bridge：Epay(易支付) 协议 ⇄ 支付宝电脑网站支付 的桥接网关。
//
// 设计目标：**不改动 new-api 一行源码**——new-api 仍然认为自己在和一个标准
// 易支付站点通信（/submit.php + MD5，或 /api/pay/submit + RSA），
// 本进程负责把它翻译成 alipay.trade.page.pay，并把支付宝的异步通知
// 按 Epay 协议回调 /api/user/epay/notify。
//
// 路由：
//
//	POST|GET /submit.php            Epay MD5 模式入口
//	POST|GET /api/pay/submit        Epay RSA  模式入口
//	POST     /alipay/notify         支付宝异步通知（验签 → 回调 new-api）
//	GET      /alipay/return         支付宝同步回跳（302 回 new-api 的 return_url）
//	GET      /healthz               健康检查
//	GET      /orders                调试：最近订单（需 ADMIN_TOKEN）
package main

import (
	"context"
	"crypto/rsa"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log"
	"net/http"
	"net/url"
	"os"
	"regexp"
	"strings"
	"time"
)

type Config struct {
	Listen          string
	PublicBase      string // 本桥对外地址，例如 https://pay.example.com
	PID             string // 发给 new-api 的“易支付商户 ID”
	MD5Key          string // MD5 模式共享密钥
	SignType        string // MD5 | RSA（须与 new-api 的 payment_setting.epay_sign_type 一致）
	PlatformPriv    *rsa.PrivateKey
	PlatformPrivRaw string // 平台私钥原文（RSA 模式给回调签名）
	MerchantPub     *rsa.PublicKey
	AllowedTypes    map[string]bool
	Alipay          AlipayConfig
	AlipayPriv      *rsa.PrivateKey
	SubjectFmt      string
	OrdersFile      string
	AdminToken      string
	HTTPClient      *http.Client
}

var (
	moneyRe    = regexp.MustCompile(`^\d{1,10}(\.\d{1,2})?$`)
	tradeNoRe  = regexp.MustCompile(`^[A-Za-z0-9_\-]{4,64}$`)
	nameSanitz = regexp.MustCompile(`[^A-Za-z0-9_\- ]`)
)

func loadConfig() (*Config, error) {
	env := func(key, def string) string {
		if v := strings.TrimSpace(os.Getenv(key)); v != "" {
			return v
		}
		return def
	}
	cfg := &Config{
		Listen:     env("LISTEN", ":8080"),
		PID:        env("EPAY_PID", ""),
		MD5Key:     env("EPAY_KEY", ""),
		SignType:   strings.ToUpper(env("EPAY_SIGN_TYPE", "MD5")),
		SubjectFmt: env("ALIPAY_SUBJECT", "API充值-{name}"),
		OrdersFile: env("ORDERS_FILE", "./data/orders.json"),
		AdminToken: env("ADMIN_TOKEN", ""),
		HTTPClient: &http.Client{Timeout: 15 * time.Second},
		Alipay: AlipayConfig{
			AppID:   env("ALIPAY_APP_ID", ""),
			Gateway: env("ALIPAY_GATEWAY", alipayGateway),
		},
	}
	if cfg.SignType != "MD5" && cfg.SignType != "RSA" {
		return nil, fmt.Errorf("EPAY_SIGN_TYPE must be MD5 or RSA, got %q", cfg.SignType)
	}
	base, err := mustHTTPBase(env("PUBLIC_BASE", ""))
	if err != nil {
		return nil, err
	}
	cfg.PublicBase = base

	for _, pair := range []struct{ key, name string }{
		{"EPAY_PID", "EPAY_PID"}, {"ALIPAY_APP_ID", "ALIPAY_APP_ID"},
	} {
		if strings.TrimSpace(os.Getenv(pair.key)) == "" {
			return nil, fmt.Errorf("%s is required", pair.name)
		}
	}

	// 支付宝密钥
	alipayPriv, err := loadKeyMaterial(env("ALIPAY_PRIVATE_KEY", ""), env("ALIPAY_PRIVATE_KEY_FILE", ""))
	if err != nil {
		return nil, err
	}
	if alipayPriv == "" {
		return nil, errors.New("ALIPAY_PRIVATE_KEY(_FILE) is required")
	}
	cfg.Alipay.PrivateKey = alipayPriv
	cfg.AlipayPriv, err = parseRSAPrivateKey(alipayPriv)
	if err != nil {
		return nil, fmt.Errorf("alipay private key: %w", err)
	}
	alipayPub, err := loadKeyMaterial(env("ALIPAY_PUBLIC_KEY", ""), env("ALIPAY_PUBLIC_KEY_FILE", ""))
	if err != nil {
		return nil, err
	}
	if alipayPub == "" {
		return nil, errors.New("ALIPAY_PUBLIC_KEY(_FILE) is required (用于验签异步通知)")
	}
	cfg.Alipay.PublicKey = alipayPub
	if _, err := parseRSAPublicKey(alipayPub); err != nil {
		return nil, fmt.Errorf("alipay public key: %w", err)
	}

	// Epay 侧密钥
	if cfg.SignType == "MD5" {
		if cfg.MD5Key == "" {
			return nil, errors.New("EPAY_KEY is required in MD5 mode")
		}
	} else {
		platformPriv, err := loadKeyMaterial(env("EPAY_PLATFORM_PRIVATE_KEY", ""), env("EPAY_PLATFORM_PRIVATE_KEY_FILE", ""))
		if err != nil {
			return nil, err
		}
		if platformPriv == "" {
			return nil, errors.New("EPAY_PLATFORM_PRIVATE_KEY(_FILE) is required in RSA mode")
		}
		cfg.PlatformPrivRaw = platformPriv
		if cfg.PlatformPriv, err = parseRSAPrivateKey(platformPriv); err != nil {
			return nil, fmt.Errorf("epay platform private key: %w", err)
		}
		merchantPub, err := loadKeyMaterial(env("EPAY_MERCHANT_PUBLIC_KEY", ""), env("EPAY_MERCHANT_PUBLIC_KEY_FILE", ""))
		if err != nil {
			return nil, err
		}
		if merchantPub == "" {
			return nil, errors.New("EPAY_MERCHANT_PUBLIC_KEY(_FILE) is required in RSA mode")
		}
		if cfg.MerchantPub, err = parseRSAPublicKey(merchantPub); err != nil {
			return nil, fmt.Errorf("epay merchant public key: %w", err)
		}
	}

	cfg.AllowedTypes = map[string]bool{}
	for _, t := range strings.Split(env("EPAY_ALLOWED_TYPES", "alipay"), ",") {
		if t = strings.TrimSpace(strings.ToLower(t)); t != "" {
			cfg.AllowedTypes[t] = true
		}
	}
	return cfg, nil
}

type server struct {
	cfg   *Config
	store *Store
}

func main() {
	log.SetFlags(log.LstdFlags | log.Lmsgprefix)
	log.SetPrefix("[epay-bridge] ")

	cfg, err := loadConfig()
	if err != nil {
		log.Fatalf("config error: %v", err)
	}
	store, err := NewStore(cfg.OrdersFile)
	if err != nil {
		log.Fatalf("store error: %v", err)
	}
	s := &server{cfg: cfg, store: store}
	httpSrv := &http.Server{
		Addr:              cfg.Listen,
		Handler:           logRequests(s.handler()),
		ReadHeaderTimeout: 10 * time.Second,
		ReadTimeout:       30 * time.Second,
		WriteTimeout:      30 * time.Second,
		IdleTimeout:       60 * time.Second,
	}
	log.Printf("listening on %s, public_base=%s, sign_type=%s, pid=%s, alipay_appid=%s",
		cfg.Listen, cfg.PublicBase, cfg.SignType, cfg.PID, cfg.Alipay.AppID)
	if err := httpSrv.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
		log.Fatalf("serve: %v", err)
	}
}

func (s *server) handler() http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("/submit.php", s.handleSubmit)
	mux.HandleFunc("/api/pay/submit", s.handleSubmit)
	mux.HandleFunc("/alipay/notify", s.handleAlipayNotify)
	mux.HandleFunc("/alipay/return", s.handleAlipayReturn)
	mux.HandleFunc("/healthz", func(w http.ResponseWriter, _ *http.Request) {
		_, _ = w.Write([]byte("ok"))
	})
	mux.HandleFunc("/orders", s.handleOrders)
	return mux
}

func logRequests(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		start := time.Now()
		next.ServeHTTP(w, r)
		log.Printf("%s %s from %s in %s", r.Method, r.RequestURI, r.RemoteAddr, time.Since(start).Round(time.Millisecond))
	})
}

// collectParams 同时接受 GET query 与 POST form（new-api 前端是自动提交 POST 表单）。
func collectParams(r *http.Request) (map[string]string, error) {
	params := map[string]string{}
	for k, v := range r.URL.Query() {
		if len(v) > 0 {
			params[k] = v[0]
		}
	}
	if err := r.ParseForm(); err != nil {
		return nil, err
	}
	for k, v := range r.PostForm {
		if len(v) > 0 {
			params[k] = v[0]
		}
	}
	return params, nil
}

func (s *server) handleSubmit(w http.ResponseWriter, r *http.Request) {
	params, err := collectParams(r)
	if err != nil {
		http.Error(w, "bad request", http.StatusBadRequest)
		return
	}
	required := []string{"pid", "type", "out_trade_no", "notify_url", "return_url", "name", "money", "sign"}
	for _, k := range required {
		if strings.TrimSpace(params[k]) == "" {
			log.Printf("submit rejected: missing %s (out_trade_no=%s)", k, params["out_trade_no"])
			http.Error(w, "missing parameter: "+k, http.StatusBadRequest)
			return
		}
	}
	if params["pid"] != s.cfg.PID {
		log.Printf("submit rejected: pid mismatch got=%q want=%q", params["pid"], s.cfg.PID)
		http.Error(w, "unknown merchant", http.StatusForbidden)
		return
	}
	// 验签：只按本桥配置的签名方式来，绝不回退到更弱的校验。
	switch s.cfg.SignType {
	case "MD5":
		if !EpayVerifyMD5(params, s.cfg.MD5Key) {
			log.Printf("submit rejected: md5 signature mismatch out_trade_no=%s", params["out_trade_no"])
			http.Error(w, "invalid signature", http.StatusForbidden)
			return
		}
	case "RSA":
		if !EpayVerifyRSA(params, s.cfg.MerchantPub) {
			log.Printf("submit rejected: rsa signature/timestamp invalid out_trade_no=%s", params["out_trade_no"])
			http.Error(w, "invalid signature", http.StatusForbidden)
			return
		}
	}

	payType := strings.ToLower(strings.TrimSpace(params["type"]))
	if !s.cfg.AllowedTypes[payType] {
		log.Printf("submit rejected: unsupported type=%q", payType)
		http.Error(w, "unsupported payment type", http.StatusBadRequest)
		return
	}
	if !moneyRe.MatchString(params["money"]) {
		http.Error(w, "invalid money", http.StatusBadRequest)
		return
	}
	if !tradeNoRe.MatchString(params["out_trade_no"]) {
		http.Error(w, "invalid out_trade_no", http.StatusBadRequest)
		return
	}
	notifyURL, err := url.Parse(strings.TrimSpace(params["notify_url"]))
	if err != nil || (notifyURL.Scheme != "https" && notifyURL.Scheme != "http") {
		http.Error(w, "invalid notify_url", http.StatusBadRequest)
		return
	}
	returnURL, err := url.Parse(strings.TrimSpace(params["return_url"]))
	if err != nil || (returnURL.Scheme != "https" && returnURL.Scheme != "http") {
		http.Error(w, "invalid return_url", http.StatusBadRequest)
		return
	}

	order, err := s.store.Put(&Order{
		OutTradeNo: params["out_trade_no"],
		Pid:        params["pid"],
		Type:       payType,
		Name:       truncate(nameSanitz.ReplaceAllString(params["name"], ""), 48),
		Money:      params["money"],
		NotifyURL:  notifyURL.String(),
		ReturnURL:  returnURL.String(),
	})
	if err != nil {
		log.Printf("submit rejected: %v", err)
		http.Error(w, "order conflict", http.StatusConflict)
		return
	}

	// 支付宝侧的同步回跳先回到本桥，验签后再 302 回 new-api。
	alipayReturn := s.cfg.PublicBase + "/alipay/return?out_trade_no=" + url.QueryEscape(order.OutTradeNo)
	form, err := AlipayPagePayForm(s.cfg.Alipay, s.cfg.AlipayPriv, order.OutTradeNo, order.Money,
		s.subject(order), s.cfg.PublicBase+"/alipay/notify", alipayReturn)
	if err != nil {
		log.Printf("build alipay form failed out_trade_no=%s err=%v", order.OutTradeNo, err)
		http.Error(w, "payment gateway unavailable", http.StatusBadGateway)
		return
	}
	log.Printf("checkout ready out_trade_no=%s money=%s type=%s alipay_return=%s", order.OutTradeNo, order.Money, order.Type, alipayReturn)
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	_, _ = w.Write([]byte(form))
}

func (s *server) subject(o *Order) string {
	sub := strings.NewReplacer("{name}", o.Name, "{amount}", o.Money).Replace(s.cfg.SubjectFmt)
	sub = strings.TrimSpace(sub)
	if sub == "" {
		sub = o.Name
	}
	return truncate(sub, 256)
}

// truncate 按 rune 截断，避免把中文切成半个 UTF-8 序列。
func truncate(s string, max int) string {
	if len(s) <= max {
		return s
	}
	r := []rune(s)
	if len(r) <= max {
		return s
	}
	return string(r[:max])
}

func (s *server) handleAlipayNotify(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
		return
	}
	if err := r.ParseForm(); err != nil {
		_, _ = w.Write([]byte("failure"))
		return
	}
	params := map[string]string{}
	for k, v := range r.PostForm {
		if len(v) > 0 {
			params[k] = v[0]
		}
	}
	outTradeNo := params["out_trade_no"]

	if err := AlipayVerifyNotify(params, s.cfg.Alipay.PublicKey); err != nil {
		log.Printf("alipay notify rejected: %v (out_trade_no=%s)", err, outTradeNo)
		_, _ = w.Write([]byte("failure"))
		return
	}
	if params["app_id"] != s.cfg.Alipay.AppID {
		log.Printf("alipay notify rejected: app_id mismatch got=%q out_trade_no=%s", params["app_id"], outTradeNo)
		_, _ = w.Write([]byte("failure"))
		return
	}
	status := params["trade_status"]
	if status != "TRADE_SUCCESS" && status != "TRADE_FINISHED" {
		log.Printf("alipay notify ignored: trade_status=%s out_trade_no=%s", status, outTradeNo)
		_, _ = w.Write([]byte("success"))
		return
	}
	order, ok := s.store.Get(outTradeNo)
	if !ok {
		log.Printf("alipay notify rejected: unknown out_trade_no=%s", outTradeNo)
		_, _ = w.Write([]byte("failure"))
		return
	}
	// 金额硬校验：支付宝实收必须等于 new-api 下单金额。
	if norm := normalizeMoney(params["total_amount"]); norm != normalizeMoney(order.Money) {
		log.Printf("alipay notify rejected: amount mismatch out_trade_no=%s alipay=%s order=%s", outTradeNo, norm, order.Money)
		_, _ = w.Write([]byte("failure"))
		return
	}

	if order.Status != StatusCredited {
		if _, err := s.store.Update(outTradeNo, func(o *Order) {
			o.Status = StatusPaid
			o.AlipayTradeNo = params["trade_no"]
			if o.PaidAt == 0 {
				o.PaidAt = time.Now().Unix()
			}
		}); err != nil {
			log.Printf("mark paid failed out_trade_no=%s err=%v", outTradeNo, err)
			_, _ = w.Write([]byte("failure"))
			return
		}
		if err := s.notifyNewAPI(outTradeNo); err != nil {
			// 回 failure，让支付宝按自己的节奏重试推送；new-api 侧到账是幂等的。
			log.Printf("callback to new-api failed out_trade_no=%s err=%v", outTradeNo, err)
			_, _ = w.Write([]byte("failure"))
			return
		}
	}
	log.Printf("paid and credited out_trade_no=%s alipay_trade_no=%s money=%s", outTradeNo, params["trade_no"], order.Money)
	_, _ = w.Write([]byte("success"))
}

// notifyNewAPI 按 Epay 协议回调 new-api（GET /api/user/epay/notify）。
func (s *server) notifyNewAPI(outTradeNo string) error {
	order, ok := s.store.Get(outTradeNo)
	if !ok {
		return fmt.Errorf("order %s vanished", outTradeNo)
	}
	if !strings.Contains(order.NotifyURL, "/api/user/epay/notify") && !strings.Contains(order.NotifyURL, "/api/subscription/epay/notify") {
		return fmt.Errorf("refusing to notify non-new-api url %q", order.NotifyURL)
	}
	callback := map[string]string{
		"pid":          order.Pid,
		"out_trade_no": order.OutTradeNo,
		"trade_no":     order.AlipayTradeNo,
		"trade_status": "TRADE_SUCCESS",
		"type":         order.Type,
		"name":         order.Name,
		"money":        order.Money,
	}
	if callback["trade_no"] == "" {
		callback["trade_no"] = "BRG" + randomHex(8)
	}
	var err error
	switch s.cfg.SignType {
	case "MD5":
		callback, err = EpayMD5Sign(callback, s.cfg.MD5Key)
	case "RSA":
		callback, err = EpayRSASign(callback, s.cfg.PlatformPriv)
	}
	if err != nil {
		return fmt.Errorf("sign callback: %w", err)
	}

	target := order.NotifyURL
	sep := "?"
	if strings.Contains(target, "?") {
		sep = "&"
	}
	target += sep + encodeQuery(callback)

	ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, target, nil)
	if err != nil {
		return err
	}
	resp, err := s.cfg.HTTPClient.Do(req)
	if err != nil {
		return err
	}
	defer resp.Body.Close()
	body, _ := io.ReadAll(io.LimitReader(resp.Body, 1<<16))
	if resp.StatusCode != http.StatusOK {
		return fmt.Errorf("new-api returned HTTP %d: %s", resp.StatusCode, strings.TrimSpace(string(body)))
	}
	if strings.TrimSpace(string(body)) != "success" {
		return fmt.Errorf("new-api replied %q (expected success)", strings.TrimSpace(string(body)))
	}
	if _, err := s.store.Update(order.OutTradeNo, func(o *Order) {
		o.Status = StatusCredited
		o.CreditedAt = time.Now().Unix()
		o.CallbackTries++
	}); err != nil {
		return err
	}
	return nil
}

// handleAlipayReturn 处理支付宝同步回跳：验签后 302 回 new-api 的 return_url。
// 注意：同步回跳只用于“跳转体验”，到账一律以异步通知为准。
func (s *server) handleAlipayReturn(w http.ResponseWriter, r *http.Request) {
	params, err := collectParams(r)
	if err != nil {
		http.Error(w, "bad request", http.StatusBadRequest)
		return
	}
	outTradeNo := params["out_trade_no"]
	order, ok := s.store.Get(outTradeNo)
	if !ok {
		http.Error(w, "unknown order", http.StatusNotFound)
		return
	}
	if len(params) > 1 {
		if err := AlipayVerifyNotify(params, s.cfg.Alipay.PublicKey); err != nil {
			log.Printf("alipay return signature invalid out_trade_no=%s err=%v", outTradeNo, err)
			http.Error(w, "invalid signature", http.StatusForbidden)
			return
		}
	}
	log.Printf("buyer returned out_trade_no=%s status=%s -> %s", outTradeNo, order.Status, order.ReturnURL)
	http.Redirect(w, r, order.ReturnURL, http.StatusFound)
}

// handleOrders 调试用：GET /orders?key=<ADMIN_TOKEN>&limit=20
func (s *server) handleOrders(w http.ResponseWriter, r *http.Request) {
	if s.cfg.AdminToken == "" || r.URL.Query().Get("key") != s.cfg.AdminToken {
		http.Error(w, "forbidden", http.StatusForbidden)
		return
	}
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	_ = r.ParseForm()
	limit := 20
	if raw := r.URL.Query().Get("limit"); raw != "" {
		if n, err := fmt.Sscanf(raw, "%d", &limit); n != 1 || err != nil {
			limit = 20
		}
	}
	body, err := json.MarshalIndent(s.store.List(limit), "", " ")
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	_, _ = w.Write(body)
}

func normalizeMoney(raw string) string {
	raw = strings.TrimSpace(raw)
	if raw == "" {
		return ""
	}
	if !moneyRe.MatchString(raw) {
		return raw
	}
	// 归一到两位小数，避免 "9.9" 与 "9.90" 误判。
	if idx := strings.IndexByte(raw, '.'); idx < 0 {
		return raw + ".00"
	} else if len(raw)-idx-1 == 1 {
		return raw + "0"
	}
	return raw
}
