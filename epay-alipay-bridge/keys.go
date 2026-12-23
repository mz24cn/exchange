package main

// RSA 密钥解析：与 new-api 依赖的 go-epay v0.0.6 保持同样的宽容度，
// 既接受 PEM，也接受“去掉首尾行的纯 Base64”；私钥支持 PKCS#8 / PKCS#1，
// 公钥支持 PKIX / PKCS#1。这样支付宝密钥工具生成的 PKCS#8 Base64 可直接使用。

import (
	"crypto"
	"crypto/rand"
	"crypto/rsa"
	"crypto/sha256"
	"crypto/x509"
	"encoding/base64"
	"encoding/pem"
	"errors"
	"fmt"
	"os"
	"strings"
)

var errInvalidKey = errors.New("invalid RSA key")

func loadKeyMaterial(raw string, filePath string) (string, error) {
	if strings.TrimSpace(raw) != "" {
		return raw, nil
	}
	if strings.TrimSpace(filePath) == "" {
		return "", nil
	}
	data, err := os.ReadFile(filePath)
	if err != nil {
		return "", fmt.Errorf("read key file %s: %w", filePath, err)
	}
	return string(data), nil
}

func decodeKeyDER(key string) ([]byte, error) {
	key = strings.TrimSpace(key)
	if key == "" {
		return nil, fmt.Errorf("%w: empty key", errInvalidKey)
	}
	if strings.HasPrefix(key, "-----BEGIN") {
		block, _ := pem.Decode([]byte(key))
		if block == nil {
			return nil, fmt.Errorf("%w: malformed PEM block", errInvalidKey)
		}
		return block.Bytes, nil
	}
	der, err := base64.StdEncoding.DecodeString(strings.Join(strings.Fields(key), ""))
	if err != nil {
		return nil, fmt.Errorf("%w: key is neither PEM nor Base64", errInvalidKey)
	}
	return der, nil
}

func parseRSAPrivateKey(key string) (*rsa.PrivateKey, error) {
	der, err := decodeKeyDER(key)
	if err != nil {
		return nil, err
	}
	if parsed, err := x509.ParsePKCS8PrivateKey(der); err == nil {
		priv, ok := parsed.(*rsa.PrivateKey)
		if !ok {
			return nil, fmt.Errorf("%w: not an RSA private key", errInvalidKey)
		}
		return priv, nil
	}
	priv, err := x509.ParsePKCS1PrivateKey(der)
	if err != nil {
		return nil, fmt.Errorf("%w: unsupported private key format", errInvalidKey)
	}
	return priv, nil
}

func parseRSAPublicKey(key string) (*rsa.PublicKey, error) {
	der, err := decodeKeyDER(key)
	if err != nil {
		return nil, err
	}
	if parsed, err := x509.ParsePKIXPublicKey(der); err == nil {
		pub, ok := parsed.(*rsa.PublicKey)
		if !ok {
			return nil, fmt.Errorf("%w: not an RSA public key", errInvalidKey)
		}
		return pub, nil
	}
	pub, err := x509.ParsePKCS1PublicKey(der)
	if err != nil {
		return nil, fmt.Errorf("%w: unsupported public key format", errInvalidKey)
	}
	return pub, nil
}

// rsaSignSHA256 生成 base64(RSA-SHA256(content))，即支付宝的 RSA2 / Epay 的 RSA。
func rsaSignSHA256(priv *rsa.PrivateKey, content string) (string, error) {
	digest := sha256.Sum256([]byte(content))
	return rsaSignSHA256Digest(priv, digest[:])
}

func rsaSignSHA256Digest(priv *rsa.PrivateKey, digest []byte) (string, error) {
	// crypto/rand 作为 salt 来源，PKCS#1 v1.5 签名是确定性的。
	sig, err := rsa.SignPKCS1v15(rand.Reader, priv, crypto.SHA256, digest)
	if err != nil {
		return "", err
	}
	return base64.StdEncoding.EncodeToString(sig), nil
}

func rsaVerifySHA256(pub *rsa.PublicKey, content, signatureB64 string) bool {
	sig, err := base64.StdEncoding.DecodeString(strings.TrimSpace(signatureB64))
	if err != nil || len(sig) == 0 {
		return false
	}
	digest := sha256.Sum256([]byte(content))
	return rsa.VerifyPKCS1v15(pub, crypto.SHA256, digest[:], sig) == nil
}
