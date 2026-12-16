// Package main — MEGA client-side crypto (stdlib only).
// Portions adapted from mustafaberatdemirci/siphon (MIT); see LICENSE.
package main

import (
	"bytes"
	"crypto/aes"
	"crypto/cipher"
	"encoding/base64"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
)

// mega's client-side encryption:
//   - content: AES-128-CTR, IV = nonce(8) || block counter(8, big-endian)
//   - attributes: AES-128-CBC, zero IV, "MEGA" prefix + JSON + zero padding
//   - integrity: per-chunk CBC-MAC (IV = nonce||nonce), folded again, XOR to 8 bytes

func b64Decode(s string) ([]byte, error) {
	s = strings.TrimSpace(s)
	s = strings.NewReplacer("+", "-", "/", "_", "=", "", ",", "").Replace(s)
	return base64.RawURLEncoding.DecodeString(s)
}

type megaKey struct {
	AES   []byte // 16: content and attribute key
	Nonce []byte // 8: upper half of CTR counter and MAC IV
	MAC   []byte // 8: expected meta-MAC
}

// unpackFileKey unpacks the 32-byte key from the link: XOR of first/last 16
// gives the AES key; last 16 are nonce(8) + meta-MAC(8).
func unpackFileKey(full []byte) (megaKey, error) {
	if len(full) != 32 {
		return megaKey{}, fmt.Errorf("file key is %d bytes, expected 32", len(full))
	}
	k := megaKey{AES: make([]byte, 16), Nonce: make([]byte, 8), MAC: make([]byte, 8)}
	for i := 0; i < 16; i++ {
		k.AES[i] = full[i] ^ full[16+i]
	}
	copy(k.Nonce, full[16:24])
	copy(k.MAC, full[24:32])
	return k, nil
}

// decryptAttrs decrypts the "at" field; a wrong key does not start with "MEGA".
func decryptAttrs(aesKey []byte, at string) (string, error) {
	raw, err := b64Decode(at)
	if err != nil {
		return "", fmt.Errorf("attributes are not base64: %w", err)
	}
	if len(raw) == 0 || len(raw)%aes.BlockSize != 0 {
		return "", fmt.Errorf("attribute length %d is not a multiple of 16", len(raw))
	}
	block, err := aes.NewCipher(aesKey)
	if err != nil {
		return "", err
	}
	cipher.NewCBCDecrypter(block, make([]byte, aes.BlockSize)).CryptBlocks(raw, raw)
	if !bytes.HasPrefix(raw, []byte("MEGA")) {
		return "", errors.New("could not decrypt attributes: key may be wrong")
	}
	js := bytes.TrimRight(raw[4:], "\x00")
	var attrs struct {
		Name string `json:"n"`
	}
	if err := json.Unmarshal(js, &attrs); err != nil {
		return "", fmt.Errorf("attributes are not JSON: %w", err)
	}
	return attrs.Name, nil
}

// decryptNodeKey unpacks a folder node key: AES-ECB block by block with the folder key.
func decryptNodeKey(folderKey, enc []byte) ([]byte, error) {
	if len(folderKey) != 16 {
		return nil, fmt.Errorf("folder key is %d bytes, expected 16", len(folderKey))
	}
	if len(enc) == 0 || len(enc)%aes.BlockSize != 0 {
		return nil, fmt.Errorf("node key is %d bytes, not a multiple of 16", len(enc))
	}
	block, err := aes.NewCipher(folderKey)
	if err != nil {
		return nil, err
	}
	out := make([]byte, len(enc))
	for i := 0; i < len(enc); i += aes.BlockSize {
		block.Decrypt(out[i:i+aes.BlockSize], enc[i:i+aes.BlockSize])
	}
	return out, nil
}

func ctrAt(block cipher.Block, nonce []byte, offset int64) cipher.Stream {
	iv := make([]byte, aes.BlockSize)
	copy(iv, nonce)
	binary.BigEndian.PutUint64(iv[8:], uint64(offset/aes.BlockSize))
	s := cipher.NewCTR(block, iv)
	if skip := int(offset % aes.BlockSize); skip > 0 {
		scratch := make([]byte, skip)
		s.XORKeyStream(scratch, scratch)
	}
	return s
}

// chunkEnd returns the end of the MAC chunk containing pos.
func chunkEnd(pos int64) int64 {
	const step = 128 << 10
	var b int64
	for i := int64(1); i <= 8; i++ {
		b += i * step
		if pos < b {
			return b
		}
	}
	const big = 1 << 20
	return b + ((pos-b)/big+1)*big
}

type macState struct {
	block      cipher.Block
	key        megaKey
	pos        int64
	fileMAC    [16]byte
	chunkMAC   [16]byte
	chunkStart int64
	partial    [16]byte
	partialN   int
}

func newMACState(block cipher.Block, key megaKey) *macState {
	m := &macState{block: block, key: key}
	m.resetChunk(0)
	return m
}

func (m *macState) resetChunk(start int64) {
	copy(m.chunkMAC[:8], m.key.Nonce)
	copy(m.chunkMAC[8:], m.key.Nonce)
	m.chunkStart = start
	m.partialN = 0
}

func (m *macState) absorb(p []byte) {
	for len(p) > 0 {
		take := aes.BlockSize - m.partialN
		if take > len(p) {
			take = len(p)
		}
		copy(m.partial[m.partialN:], p[:take])
		m.partialN += take
		p = p[take:]
		if m.partialN == aes.BlockSize {
			m.macBlock(m.partial[:])
			m.partialN = 0
		}
	}
}

func (m *macState) macBlock(b []byte) {
	for i := 0; i < aes.BlockSize; i++ {
		m.chunkMAC[i] ^= b[i]
	}
	m.block.Encrypt(m.chunkMAC[:], m.chunkMAC[:])
}

func (m *macState) finishChunk() {
	if m.partialN > 0 {
		for i := m.partialN; i < aes.BlockSize; i++ {
			m.partial[i] = 0
		}
		m.macBlock(m.partial[:])
		m.partialN = 0
	}
	for i := 0; i < aes.BlockSize; i++ {
		m.fileMAC[i] ^= m.chunkMAC[i]
	}
	m.block.Encrypt(m.fileMAC[:], m.fileMAC[:])
}

func (m *macState) write(p []byte) {
	for len(p) > 0 {
		end := chunkEnd(m.pos)
		n := int64(len(p))
		if room := end - m.pos; room < n {
			n = room
		}
		m.absorb(p[:n])
		m.pos += n
		p = p[n:]
		if m.pos == end {
			m.finishChunk()
			m.resetChunk(m.pos)
		}
	}
}

func (m *macState) verify() error {
	if m.pos > m.chunkStart {
		m.finishChunk()
		m.resetChunk(m.pos)
	}
	out := make([]byte, 8)
	for i := 0; i < 4; i++ {
		out[i] = m.fileMAC[i] ^ m.fileMAC[4+i]
		out[4+i] = m.fileMAC[8+i] ^ m.fileMAC[12+i]
	}
	if !bytes.Equal(out, m.key.MAC) {
		return fmt.Errorf("meta-MAC mismatch")
	}
	return nil
}
