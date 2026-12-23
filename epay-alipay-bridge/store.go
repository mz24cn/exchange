package main

// 轻量订单存储：JSON 文件 + 进程内锁，单机足够（无需 MySQL/Redis）。
// 幂等：同一 out_trade_no 只会在首次支付成功时触发一次对 new-api 的回调。

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"sync"
	"time"
)

const (
	StatusPending  = "pending"
	StatusPaid     = "paid"
	StatusCredited = "credited" // new-api 已回 success
)

type Order struct {
	OutTradeNo    string `json:"out_trade_no"`
	Pid           string `json:"pid"`
	Type          string `json:"type"`
	Name          string `json:"name"`
	Money         string `json:"money"`
	NotifyURL     string `json:"notify_url"`
	ReturnURL     string `json:"return_url"`
	Status        string `json:"status"`
	AlipayTradeNo string `json:"alipay_trade_no,omitempty"`
	CreatedAt     int64  `json:"created_at"`
	PaidAt        int64  `json:"paid_at,omitempty"`
	CreditedAt    int64  `json:"credited_at,omitempty"`
	CallbackTries int    `json:"callback_tries,omitempty"`
}

type Store struct {
	mu     sync.Mutex
	path   string
	orders map[string]*Order
}

func NewStore(path string) (*Store, error) {
	s := &Store{path: path, orders: map[string]*Order{}}
	if path == "" {
		return s, nil
	}
	if err := os.MkdirAll(filepath.Dir(path), 0o750); err != nil {
		return nil, err
	}
	data, err := os.ReadFile(path)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return s, nil
		}
		return nil, err
	}
	if len(strings.TrimSpace(string(data))) == 0 {
		return s, nil
	}
	if err := json.Unmarshal(data, &s.orders); err != nil {
		return nil, fmt.Errorf("parse %s: %w", path, err)
	}
	return s, nil
}

func (s *Store) flushLocked() error {
	if s.path == "" {
		return nil
	}
	data, err := json.MarshalIndent(s.orders, "", " ")
	if err != nil {
		return err
	}
	tmp := s.path + ".tmp"
	if err := os.WriteFile(tmp, data, 0o600); err != nil {
		return err
	}
	return os.Rename(tmp, s.path)
}

// Put 幂等落单：已存在且关键字段一致则复用，金额/回调地址不同则拒绝（防串单）。
func (s *Store) Put(o *Order) (*Order, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if existing, ok := s.orders[o.OutTradeNo]; ok {
		if existing.Money != o.Money || existing.NotifyURL != o.NotifyURL {
			return nil, fmt.Errorf("order %s already exists with different money/notify_url", o.OutTradeNo)
		}
		return existing, nil
	}
	o.CreatedAt = time.Now().Unix()
	if o.Status == "" {
		o.Status = StatusPending
	}
	s.orders[o.OutTradeNo] = o
	if err := s.flushLocked(); err != nil {
		return nil, err
	}
	return o, nil
}

func (s *Store) Get(outTradeNo string) (*Order, bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	o, ok := s.orders[outTradeNo]
	return o, ok
}

func (s *Store) Update(outTradeNo string, fn func(*Order)) (*Order, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	o, ok := s.orders[outTradeNo]
	if !ok {
		return nil, fmt.Errorf("order %s not found", outTradeNo)
	}
	fn(o)
	if err := s.flushLocked(); err != nil {
		return nil, err
	}
	return o, nil
}

func (s *Store) List(limit int) []*Order {
	s.mu.Lock()
	defer s.mu.Unlock()
	all := make([]*Order, 0, len(s.orders))
	for _, o := range s.orders {
		all = append(all, o)
	}
	sort.Slice(all, func(i, j int) bool { return all[i].CreatedAt > all[j].CreatedAt })
	if limit > 0 && len(all) > limit {
		all = all[:limit]
	}
	return all
}
