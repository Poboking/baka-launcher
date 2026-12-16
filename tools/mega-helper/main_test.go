package main

import (
	"bytes"
	"crypto/aes"
	"crypto/cipher"
	"encoding/base64"
	"encoding/json"
	"testing"
)

// 风险：MEGA 链接解析接受非 MEGA 域名或长度不对的密钥，后续下载拿到错密钥只报网络错。
func TestParseMegaRef(t *testing.T) {
	key := make([]byte, 32)
	for i := range key {
		key[i] = byte(i + 1)
	}
	keyStr := base64.RawURLEncoding.EncodeToString(key)
	ref, err := parseMegaRef("https://mega.nz/file/ABC123#" + keyStr)
	if err != nil {
		t.Fatalf("file link should parse: %v", err)
	}
	if ref.kind != refFile || ref.handle != "ABC123" || !bytes.Equal(ref.key, key) {
		t.Fatalf("unexpected parse result: %+v", ref)
	}

	folderKey := make([]byte, 16)
	folderKeyStr := base64.RawURLEncoding.EncodeToString(folderKey)
	fref, err := parseMegaRef("https://mega.nz/folder/FOLDER1#" + folderKeyStr)
	if err != nil || fref.kind != refFolder || fref.handle != "FOLDER1" {
		t.Fatalf("folder link should parse: %+v %v", fref, err)
	}

	if _, err := parseMegaRef("https://evil.example/file/ABC#" + keyStr); err == nil {
		t.Fatal("non-mega host must be rejected")
	}
	if _, err := parseMegaRef("https://mega.nz/file/ABC#short"); err == nil {
		t.Fatal("short key must be rejected")
	}
}

// 风险：属性解密/密钥拆包口径与 MEGA 不一致，所有公开文件都会「密钥错误」。
func TestDecryptAttrsAndUnpackKey(t *testing.T) {
	aesKey := []byte("0123456789abcdef")
	nonce := []byte("abcdefgh")
	mac := []byte("12345678")
	block, err := aes.NewCipher(aesKey)
	if err != nil {
		t.Fatal(err)
	}
	attrs, _ := json.Marshal(map[string]string{"n": "erauma.zip"})
	plain := make([]byte, 4+len(attrs))
	copy(plain, "MEGA")
	copy(plain[4:], attrs)
	for len(plain)%aes.BlockSize != 0 {
		plain = append(plain, 0)
	}
	enc := make([]byte, len(plain))
	cipher.NewCBCEncrypter(block, make([]byte, aes.BlockSize)).CryptBlocks(enc, plain)
	name, err := decryptAttrs(aesKey, base64.RawURLEncoding.EncodeToString(enc))
	if err != nil || name != "erauma.zip" {
		t.Fatalf("decrypt attrs: name=%q err=%v", name, err)
	}

	full := make([]byte, 32)
	copy(full[16:24], nonce)
	copy(full[24:32], mac)
	for i := 0; i < 16; i++ {
		full[i] = aesKey[i] ^ full[16+i]
	}
	key, err := unpackFileKey(full)
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(key.AES, aesKey) || !bytes.Equal(key.Nonce, nonce) || !bytes.Equal(key.MAC, mac) {
		t.Fatalf("unpack key mismatch: %+v", key)
	}
}

// 风险：大文件分块 MAC 边界算错，下载完成却总是校验失败（或截断位置不对）。
func TestChunkEndBoundaries(t *testing.T) {
	const KiB = 1024
	if chunkEnd(0) != 128*KiB {
		t.Fatalf("chunkEnd(0) = %d", chunkEnd(0))
	}
	if chunkEnd(128*KiB) != 384*KiB {
		t.Fatalf("chunkEnd(128K) = %d", chunkEnd(128*KiB))
	}
	if chunkEnd(384*KiB) != 768*KiB {
		t.Fatalf("chunkEnd(384K) = %d", chunkEnd(384*KiB))
	}
}

// 风险：MEGA API 给的下载地址是明文 http，直接沿用会把下载内容暴露给中间人，
// 并在拦截明文 CDN 的网络里直接失败。
func TestDownloadURLUpgradesToHTTPS(t *testing.T) {
	got := httpsDownloadURL("http://gfs1.userstorage.mega.co.nz/dl/abc")
	if got != "https://gfs1.userstorage.mega.co.nz/dl/abc" {
		t.Fatalf("got %q", got)
	}
	already := "https://gfs1.userstorage.mega.co.nz/dl/abc"
	if httpsDownloadURL(already) != already {
		t.Fatal("https URL must stay unchanged")
	}
}

// 风险：错误详情里原样带出 `#key`，等于把解密密钥写进诊断信息。
func TestRedactRemovesFragmentAndQuery(t *testing.T) {
	got := redact("https://mega.nz/folder/ABC#secretKey?x=1")
	if got != "https://mega.nz/folder/ABC" {
		t.Fatalf("redact got %q", got)
	}
}
