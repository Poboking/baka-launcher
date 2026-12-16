// baka-mega-helper: MEGA 公开链接下载伴随进程（stdio JSON Lines，协议 v1）。
//
// 与启动器主仓零链接：单独编译、单独签名、按需安装。
// 协议：
//
//	请求  {"id":1,"op":"hello"}
//	      {"id":2,"op":"list","ref":"https://mega.nz/folder/..."}
//	      {"id":3,"op":"fetch","ref":"...","entryId":"...","dest":"<暂存路径>"}
//	      {"id":4,"op":"cancel","target":3}
//	响应  {"id":1,"ok":true,"v":1,"kinds":["mega"]}
//	      {"id":3,"event":"progress","done":123,"total":456}
//	      {"id":3,"ok":false,"code":"SOURCE_QUOTA_EXCEEDED","message":"...","detail":"..."}
//
// 约束：stdout 只写 JSON 行；`#key` 不进日志/错误详情；HTTP 509 映射 SOURCE_QUOTA_EXCEEDED。
// 部分 MEGA 协议与加密实现参考 mustafaberatdemirci/siphon（MIT），见 LICENSE。
package main

import (
	"bufio"
	"bytes"
	"context"
	"crypto/aes"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

const (
	protocolVersion = 1
	helperVersion   = "0.1.0"
	megaAPI         = "https://g.api.mega.co.nz/cs"
	userAgent       = "BakaLauncher-MegaHelper/0.1"
)

type apiErr struct {
	Code    string
	Message string
	Detail  string
}

func (e *apiErr) Error() string { return e.Message }

func errf(code, message, format string, args ...any) *apiErr {
	return &apiErr{Code: code, Message: message, Detail: fmt.Sprintf(format, args...)}
}

type request struct {
	ID      int64  `json:"id"`
	Op      string `json:"op"`
	Ref     string `json:"ref"`
	EntryID string `json:"entryId"`
	Dest    string `json:"dest"`
	Target  int64  `json:"target"`
}

type writer struct {
	mu  sync.Mutex
	enc *json.Encoder
}

func (w *writer) send(value map[string]any) {
	w.mu.Lock()
	defer w.mu.Unlock()
	_ = w.enc.Encode(value)
}

func main() {
	// 参数（如 --baka-rpc）只为兼容宿主启动约定，当前不需要解析。
	out := &writer{enc: json.NewEncoder(os.Stdout)}
	rootCtx, cancelAll := context.WithCancel(context.Background())
	defer cancelAll()

	var activeMu sync.Mutex
	active := map[int64]context.CancelFunc{}
	var wg sync.WaitGroup

	scanner := bufio.NewScanner(os.Stdin)
	scanner.Buffer(make([]byte, 64*1024), 4*1024*1024)
	for scanner.Scan() {
		line := strings.TrimSpace(scanner.Text())
		if line == "" {
			continue
		}
		var req request
		if err := json.Unmarshal([]byte(line), &req); err != nil {
			out.send(map[string]any{"ok": false, "code": "INTERNAL", "message": "请求无法解析"})
			continue
		}
		if req.Op == "cancel" {
			activeMu.Lock()
			if cancel, ok := active[req.Target]; ok {
				cancel()
			}
			activeMu.Unlock()
			out.send(map[string]any{"id": req.ID, "ok": true})
			continue
		}
		reqCtx, cancel := context.WithCancel(rootCtx)
		activeMu.Lock()
		active[req.ID] = cancel
		activeMu.Unlock()
		wg.Add(1)
		go func(req request, ctx context.Context, cancel context.CancelFunc) {
			defer wg.Done()
			defer cancel()
			defer func() {
				activeMu.Lock()
				delete(active, req.ID)
				activeMu.Unlock()
			}()
			handle(ctx, out, req)
		}(req, reqCtx, cancel)
	}
	cancelAll()
	wg.Wait()
}

func handle(ctx context.Context, out *writer, req request) {
	switch req.Op {
	case "hello":
		out.send(map[string]any{
			"id":    req.ID,
			"ok":    true,
			"v":     protocolVersion,
			"build": helperVersion,
			"kinds": []string{"mega"},
		})
	case "list":
		entries, err := handleList(ctx, req.Ref)
		if err != nil {
			writeError(out, req.ID, err)
			return
		}
		out.send(map[string]any{"id": req.ID, "ok": true, "entries": entries})
	case "fetch":
		got, err := handleFetch(ctx, out, req)
		if err != nil {
			writeError(out, req.ID, err)
			return
		}
		out.send(map[string]any{"id": req.ID, "ok": true, "bytes": got})
	default:
		writeError(out, req.ID, errf("INTERNAL", "未知操作", "op=%s", req.Op))
	}
}

func writeError(out *writer, id int64, err error) {
	var ae *apiErr
	if errors.As(err, &ae) {
		out.send(map[string]any{
			"id":      id,
			"ok":      false,
			"code":    ae.Code,
			"message": ae.Message,
			"detail":  ae.Detail,
		})
		return
	}
	if errors.Is(err, context.Canceled) {
		out.send(map[string]any{
			"id": id, "ok": false, "code": "INTERNAL", "message": "操作已取消",
		})
		return
	}
	out.send(map[string]any{
		"id": id, "ok": false, "code": "INTERNAL", "message": "操作未能完成", "detail": err.Error(),
	})
}

// MEGA 的 g 字段给的是 http 下载地址；升级成 https，避免明文传输与中间人改写，
// 也避开部分网络对明文 CDN 的拦截。内容完整性仍由文件密钥的 MAC 兜底。
func httpsDownloadURL(raw string) string {
	if strings.HasPrefix(raw, "http://") {
		return "https://" + strings.TrimPrefix(raw, "http://")
	}
	return raw
}

// redact strips the URL fragment (the decryption key) and query from a link.
func redact(raw string) string {
	s := strings.TrimSpace(raw)
	if i := strings.IndexByte(s, '#'); i >= 0 {
		s = s[:i]
	}
	if i := strings.IndexByte(s, '?'); i >= 0 {
		s = s[:i]
	}
	return s
}

/* ------------------------------- MEGA 链接 ------------------------------- */

type refKind int

const (
	refFile refKind = iota
	refFolder
)

type megaRef struct {
	kind   refKind
	handle string
	key    []byte
	node   string
}

func parseMegaRef(raw string) (megaRef, error) {
	raw = strings.TrimSpace(raw)
	if raw == "" {
		return megaRef{}, errf("SOURCE_LINK_INVALID", "来源链接无效", "空链接")
	}
	if !strings.Contains(raw, "//") {
		raw = "https://" + raw
	}
	u, err := url.Parse(raw)
	if err != nil {
		return megaRef{}, errf("SOURCE_LINK_INVALID", "来源链接无效", "链接无法解析")
	}
	host := strings.ToLower(u.Hostname())
	allowed := host == "mega.nz" || strings.HasSuffix(host, ".mega.nz") ||
		host == "mega.co.nz" || strings.HasSuffix(host, ".mega.co.nz")
	if !allowed {
		return megaRef{}, errf("SOURCE_LINK_INVALID", "来源链接无效", "不是 MEGA 域名")
	}

	var ref megaRef
	frag := u.Fragment
	seg := strings.Split(strings.Trim(u.Path, "/"), "/")
	switch {
	case len(seg) >= 2 && (seg[0] == "file" || seg[0] == "folder"):
		ref.handle = seg[1]
		parts := strings.Split(frag, "/")
		keyStr := ""
		if len(parts) > 0 {
			keyStr = parts[0]
		}
		if seg[0] == "file" {
			ref.kind = refFile
		} else {
			ref.kind = refFolder
			if len(parts) >= 3 && (parts[1] == "file" || parts[1] == "folder") {
				ref.node = parts[2]
			}
		}
		ref.key, err = b64Decode(keyStr)
	case strings.HasPrefix(frag, "F!"):
		ref.kind = refFolder
		rest := strings.TrimPrefix(frag, "F!")
		if i := strings.IndexAny(rest, "!?"); i >= 0 {
			ref.handle = rest[:i]
			rest = rest[i+1:]
			if j := strings.IndexAny(rest, "!?"); j >= 0 {
				ref.key, err = b64Decode(rest[:j])
				ref.node = rest[j+1:]
			} else {
				ref.key, err = b64Decode(rest)
			}
		}
	case strings.HasPrefix(frag, "!"):
		ref.kind = refFile
		rest := strings.TrimPrefix(frag, "!")
		if i := strings.Index(rest, "!"); i >= 0 {
			ref.handle = rest[:i]
			ref.key, err = b64Decode(rest[i+1:])
		}
	default:
		return megaRef{}, errf("SOURCE_LINK_INVALID", "来源链接无效", "不是 MEGA 文件/文件夹链接")
	}
	if err != nil {
		return megaRef{}, errf("SOURCE_LINK_INVALID", "来源链接无效", "链接密钥不是 base64")
	}
	if ref.handle == "" {
		return megaRef{}, errf("SOURCE_LINK_INVALID", "来源链接无效", "缺少文件标识")
	}
	want := 32
	if ref.kind == refFolder {
		want = 16
	}
	if len(ref.key) != want {
		return megaRef{}, errf("SOURCE_LINK_INVALID", "来源链接无效", "链接密钥长度不对（可能被截断）")
	}
	return ref, nil
}

/* --------------------------------- HTTP --------------------------------- */

var clients = struct {
	api *http.Client
	cdn *http.Client
}{
	api: &http.Client{
		Timeout: 30 * time.Second,
		Transport: &http.Transport{
			Proxy:               http.ProxyFromEnvironment,
			TLSHandshakeTimeout: 15 * time.Second,
		},
	},
	cdn: &http.Client{
		Transport: &http.Transport{
			Proxy:                 http.ProxyFromEnvironment,
			TLSHandshakeTimeout:   15 * time.Second,
			ResponseHeaderTimeout: 45 * time.Second,
			IdleConnTimeout:       30 * time.Second,
		},
	},
}

var apiSeq atomic.Int64

type transientErr struct{ code int }

func (e *transientErr) Error() string { return fmt.Sprintf("mega transient %d", e.code) }

func mapAPIError(code int) error {
	switch code {
	case -3, -4, -18:
		return &transientErr{code: code}
	case -2:
		return errf("SOURCE_LINK_INVALID", "来源链接无效", "MEGA API -2：文件标识无效")
	case -9:
		return errf("SOURCE_LINK_INVALID", "来源链接无效", "文件不存在或已被删除")
	case -11:
		return errf("SOURCE_LINK_INVALID", "来源链接无效", "无权访问该文件")
	case -14:
		return errf("SOURCE_LINK_INVALID", "来源链接无效", "链接密钥无效")
	case -16:
		return errf("SOURCE_LINK_INVALID", "来源链接无效", "文件已被封禁")
	case -17:
		return errf("SOURCE_QUOTA_EXCEEDED", "网盘下载额度已用尽，请稍后再试", "MEGA 流量额度用尽（-17）")
	default:
		return errf("SOURCE_NETWORK", "网络连接失败", "MEGA API 错误 %d", code)
	}
}

func callAPI(ctx context.Context, folder string, cmds []any) ([]json.RawMessage, error) {
	payload, err := json.Marshal(cmds)
	if err != nil {
		return nil, errf("INTERNAL", "请求序列化失败", "%v", err)
	}
	var last error
	for attempt := 0; attempt < 4; attempt++ {
		if attempt > 0 {
			wait := time.Duration(1<<uint(attempt-1)) * time.Second
			select {
			case <-ctx.Done():
				return nil, ctx.Err()
			case <-time.After(wait):
			}
		}
		results, err := callAPIOnce(ctx, folder, payload)
		if err == nil {
			return results, nil
		}
		last = err
		var te *transientErr
		if !errors.As(err, &te) {
			return nil, err
		}
	}
	return nil, errf("SOURCE_NETWORK", "网络连接失败", "MEGA API 暂时不可用：%v", last)
}

func callAPIOnce(ctx context.Context, folder string, payload []byte) ([]json.RawMessage, error) {
	endpoint := fmt.Sprintf("%s?id=%d", megaAPI, apiSeq.Add(1))
	if folder != "" {
		endpoint += "&n=" + url.QueryEscape(folder)
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, endpoint, bytes.NewReader(payload))
	if err != nil {
		return nil, errf("SOURCE_NETWORK", "网络连接失败", "无法构造 MEGA 请求")
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("User-Agent", userAgent)
	resp, err := clients.api.Do(req)
	if err != nil {
		if ctx.Err() != nil {
			return nil, ctx.Err()
		}
		return nil, errf("SOURCE_NETWORK", "网络连接失败", "MEGA API 不可达")
	}
	defer resp.Body.Close()
	body, _ := io.ReadAll(io.LimitReader(resp.Body, 8<<20))
	if resp.StatusCode == http.StatusTooManyRequests || resp.StatusCode >= 500 {
		return nil, &transientErr{code: -resp.StatusCode}
	}
	if resp.StatusCode != http.StatusOK {
		return nil, errf("SOURCE_NETWORK", "网络连接失败", "MEGA API HTTP %d", resp.StatusCode)
	}
	trimmed := bytes.TrimSpace(body)
	if len(trimmed) == 0 {
		return nil, errf("SOURCE_NETWORK", "网络连接失败", "MEGA API 返回空响应")
	}
	if trimmed[0] != '[' {
		code, cerr := strconv.Atoi(string(trimmed))
		if cerr != nil {
			return nil, errf("SOURCE_NETWORK", "网络连接失败", "MEGA API 响应无法解析")
		}
		return nil, mapAPIError(code)
	}
	var results []json.RawMessage
	if err := json.Unmarshal(trimmed, &results); err != nil {
		return nil, errf("SOURCE_NETWORK", "网络连接失败", "MEGA API 响应不是 JSON 数组")
	}
	return results, nil
}

func decodeResult(raw json.RawMessage, out any) error {
	trimmed := bytes.TrimSpace(raw)
	if len(trimmed) > 0 && (trimmed[0] == '-' || (trimmed[0] >= '0' && trimmed[0] <= '9')) {
		code, err := strconv.Atoi(string(trimmed))
		if err != nil {
			return errf("SOURCE_NETWORK", "网络连接失败", "MEGA API 结果无法解析")
		}
		return mapAPIError(code)
	}
	if err := json.Unmarshal(trimmed, out); err != nil {
		return errf("SOURCE_NETWORK", "网络连接失败", "MEGA API 结果无法解析")
	}
	return nil
}

/* ------------------------------- 协议形状 ------------------------------- */

type megaGetResp struct {
	Size  int64  `json:"s"`
	Attrs string `json:"at"`
	URL   string `json:"g"`
	Err   int    `json:"e"`
}

type megaNode struct {
	Handle string `json:"h"`
	Parent string `json:"p"`
	Type   int    `json:"t"`
	Attrs  string `json:"a"`
	Key    string `json:"k"`
	Size   int64  `json:"s"`
}

type megaFile struct {
	node   string
	packed []byte
	name   string
	dir    string
	size   int64
}

type entryDTO struct {
	EntryID string `json:"entryId"`
	Name    string `json:"name"`
	Size    int64  `json:"size,omitempty"`
	IsDir   bool   `json:"isDir"`
}

type megaItem struct {
	url  string
	key  megaKey
	size int64
	name string
}

/* ------------------------------- 文件夹列表 ------------------------------- */

func nodeKeyCandidates(ref megaRef, root string, n megaNode) [][]byte {
	var preferred, others [][]byte
	for _, part := range strings.Split(n.Key, "/") {
		i := strings.Index(part, ":")
		if i < 0 {
			continue
		}
		enc, err := b64Decode(part[i+1:])
		if err != nil {
			continue
		}
		dec, err := decryptNodeKey(ref.key, enc)
		if err != nil {
			continue
		}
		if part[:i] == root {
			preferred = append(preferred, dec)
		} else {
			others = append(others, dec)
		}
	}
	return append(preferred, others...)
}

func megaRootOf(nodes []megaNode, byHandle map[string]megaNode) string {
	for _, n := range nodes {
		if n.Type == 1 {
			if _, ok := byHandle[n.Parent]; !ok {
				return n.Handle
			}
		}
	}
	if len(nodes) > 0 {
		return nodes[0].Handle
	}
	return ""
}

func fileKeyOf(ref megaRef, root string, n megaNode) ([]byte, string, error) {
	if n.Key == "" {
		return nil, "", errors.New("k field is empty")
	}
	candidates := nodeKeyCandidates(ref, root, n)
	if len(candidates) == 0 {
		return nil, "", errors.New("no key in k field")
	}
	for _, cand := range candidates {
		key, err := unpackFileKey(cand)
		if err != nil {
			continue
		}
		name, err := decryptAttrs(key.AES, n.Attrs)
		if err != nil || name == "" {
			continue
		}
		return cand, name, nil
	}
	return nil, "", errors.New("no key candidate decrypted attributes")
}

func listFolder(ctx context.Context, ref megaRef) ([]megaFile, error) {
	results, err := callAPI(ctx, ref.handle, []any{map[string]any{"a": "f", "c": 1, "r": 1}})
	if err != nil {
		return nil, err
	}
	if len(results) == 0 {
		return nil, errf("SOURCE_LINK_INVALID", "来源链接无效", "MEGA API 未返回文件夹列表")
	}
	var tree struct {
		Nodes []megaNode `json:"f"`
	}
	if err := decodeResult(results[0], &tree); err != nil {
		return nil, err
	}
	if len(tree.Nodes) == 0 {
		return nil, errf("SOURCE_LINK_INVALID", "来源链接无效", "文件夹为空或无法列出")
	}
	byHandle := map[string]megaNode{}
	for _, n := range tree.Nodes {
		byHandle[n.Handle] = n
	}
	root := megaRootOf(tree.Nodes, byHandle)

	folderName := map[string]string{}
	for _, n := range tree.Nodes {
		if n.Type != 1 {
			continue
		}
		folderName[n.Handle] = n.Handle
		candidates := append(nodeKeyCandidates(ref, root, n), ref.key)
		for _, dk := range candidates {
			if len(dk) != 16 {
				continue
			}
			if name, err := decryptAttrs(dk, n.Attrs); err == nil && name != "" {
				folderName[n.Handle] = name
				break
			}
		}
	}
	pathOf := func(h string) string {
		var parts []string
		for cur, steps := h, 0; cur != "" && steps <= len(byHandle); steps++ {
			n, ok := byHandle[cur]
			if !ok {
				break
			}
			parts = append([]string{folderName[cur]}, parts...)
			if cur == root {
				break
			}
			cur = n.Parent
		}
		return strings.Join(parts, "/")
	}

	var out []megaFile
	for _, n := range tree.Nodes {
		if n.Type != 0 {
			continue
		}
		packed, name, err := fileKeyOf(ref, root, n)
		if err != nil {
			continue
		}
		out = append(out, megaFile{
			node: n.Handle, packed: packed, name: name, dir: pathOf(n.Parent), size: n.Size,
		})
	}
	if len(out) == 0 {
		return nil, errf("SOURCE_LINK_INVALID", "来源链接无效", "分享里没有可下载的文件")
	}
	return out, nil
}

func resolveItem(ctx context.Context, ref megaRef, entryID string) (megaItem, error) {
	if ref.kind == refFile {
		results, err := callAPI(ctx, "", []any{map[string]any{"a": "g", "g": 1, "p": ref.handle}})
		if err != nil {
			return megaItem{}, err
		}
		if len(results) == 0 {
			return megaItem{}, errf("SOURCE_LINK_INVALID", "来源链接无效", "MEGA API 未返回文件信息")
		}
		var g megaGetResp
		if err := decodeResult(results[0], &g); err != nil {
			return megaItem{}, err
		}
		if g.Err != 0 {
			return megaItem{}, mapAPIError(g.Err)
		}
		if g.URL == "" {
			return megaItem{}, errf("SOURCE_LINK_INVALID", "来源链接无效", "MEGA API 未返回下载地址")
		}
		key, err := unpackFileKey(ref.key)
		if err != nil {
			return megaItem{}, errf("SOURCE_LINK_INVALID", "来源链接无效", "链接密钥无效")
		}
		name := ""
		if g.Attrs != "" {
			name, err = decryptAttrs(key.AES, g.Attrs)
			if err != nil {
				return megaItem{}, errf("SOURCE_LINK_INVALID", "来源链接无效", "密钥与文件不匹配")
			}
		}
		return megaItem{url: httpsDownloadURL(g.URL), key: key, size: g.Size, name: name}, nil
	}

	files, err := listFolder(ctx, ref)
	if err != nil {
		return megaItem{}, err
	}
	want := strings.TrimSpace(entryID)
	if want == "" {
		want = ref.node
	}
	var chosen *megaFile
	if want != "" {
		for i := range files {
			if files[i].node == want {
				chosen = &files[i]
				break
			}
		}
		if chosen == nil {
			return megaItem{}, errf("SOURCE_LINK_INVALID", "来源链接无效", "分享里没有指定文件")
		}
	} else if len(files) == 1 {
		chosen = &files[0]
	} else {
		return megaItem{}, errf("SOURCE_LINK_INVALID", "来源链接无效", "分享里有 %d 个文件，来源必须指定 fileId", len(files))
	}

	results, err := callAPI(ctx, ref.handle, []any{map[string]any{"a": "g", "g": 1, "n": chosen.node}})
	if err != nil {
		return megaItem{}, err
	}
	if len(results) == 0 {
		return megaItem{}, errf("SOURCE_LINK_INVALID", "来源链接无效", "MEGA API 未返回文件信息")
	}
	var g megaGetResp
	if err := decodeResult(results[0], &g); err != nil {
		return megaItem{}, err
	}
	if g.Err != 0 {
		return megaItem{}, mapAPIError(g.Err)
	}
	if g.URL == "" {
		return megaItem{}, errf("SOURCE_LINK_INVALID", "来源链接无效", "MEGA API 未返回下载地址")
	}
	key, err := unpackFileKey(chosen.packed)
	if err != nil {
		return megaItem{}, errf("SOURCE_LINK_INVALID", "来源链接无效", "文件密钥无效")
	}
	size := g.Size
	if size <= 0 {
		size = chosen.size
	}
	return megaItem{url: httpsDownloadURL(g.URL), key: key, size: size, name: chosen.name}, nil
}

func handleList(ctx context.Context, rawRef string) ([]entryDTO, error) {
	ref, err := parseMegaRef(rawRef)
	if err != nil {
		return nil, err
	}
	if ref.kind == refFile {
		item, err := resolveItem(ctx, ref, "")
		if err != nil {
			return nil, err
		}
		return []entryDTO{{EntryID: ref.handle, Name: item.name, Size: item.size, IsDir: false}}, nil
	}
	files, err := listFolder(ctx, ref)
	if err != nil {
		return nil, err
	}
	entries := make([]entryDTO, 0, len(files))
	for _, file := range files {
		name := file.name
		if file.dir != "" {
			name = file.dir + "/" + file.name
		}
		entries = append(entries, entryDTO{
			EntryID: file.node,
			Name:    name,
			Size:    file.size,
			IsDir:   false,
		})
	}
	return entries, nil
}

func handleFetch(ctx context.Context, out *writer, req request) (int64, error) {
	if strings.TrimSpace(req.Dest) == "" {
		return 0, errf("SOURCE_LINK_INVALID", "来源链接无效", "缺少暂存目标路径")
	}
	ref, err := parseMegaRef(req.Ref)
	if err != nil {
		return 0, err
	}
	item, err := resolveItem(ctx, ref, req.EntryID)
	if err != nil {
		return 0, err
	}
	dest := req.Dest
	if _, err := os.Stat(dest); err == nil {
		return 0, errf("SOURCE_LINK_INVALID", "来源链接无效", "暂存目标已存在")
	}
	if err := os.MkdirAll(filepath.Dir(dest), 0o755); err != nil {
		return 0, errf("SOURCE_LINK_INVALID", "来源链接无效", "无法创建暂存目录")
	}
	tmp := dest + ".part"
	_ = os.Remove(tmp)
	cleanup := func() { _ = os.Remove(tmp) }

	httpReq, err := http.NewRequestWithContext(ctx, http.MethodGet, item.url, nil)
	if err != nil {
		return 0, errf("SOURCE_LINK_INVALID", "来源链接无效", "下载地址无效")
	}
	httpReq.Header.Set("User-Agent", userAgent)
	resp, err := clients.cdn.Do(httpReq)
	if err != nil {
		if ctx.Err() != nil {
			return 0, ctx.Err()
		}
		return 0, errf("SOURCE_NETWORK", "网络连接失败", "MEGA 下载请求失败")
	}
	defer resp.Body.Close()
	switch resp.StatusCode {
	case http.StatusOK, http.StatusPartialContent:
	case 509:
		return 0, errf("SOURCE_QUOTA_EXCEEDED", "网盘下载额度已用尽，请稍后再试", "HTTP 509")
	case http.StatusForbidden:
		return 0, errf("SOURCE_LINK_INVALID", "来源链接无效", "MEGA 下载地址已失效")
	default:
		return 0, errf("SOURCE_NETWORK", "网络连接失败", "MEGA 下载 HTTP %d", resp.StatusCode)
	}

	file, err := os.OpenFile(tmp, os.O_CREATE|os.O_WRONLY|os.O_TRUNC, 0o644)
	if err != nil {
		cleanup()
		return 0, errf("SOURCE_LINK_INVALID", "来源链接无效", "无法写入暂存文件")
	}
	block, err := aes.NewCipher(item.key.AES)
	if err != nil {
		_ = file.Close()
		cleanup()
		return 0, errf("SOURCE_LINK_INVALID", "来源链接无效", "文件密钥无效")
	}
	stream := ctrAt(block, item.key.Nonce, 0)
	mac := newMACState(block, item.key)
	buf := make([]byte, 256*1024)
	var done int64
	total := item.size
	lastReport := time.Time{}
	emit := func(force bool) {
		now := time.Now()
		if !force && now.Sub(lastReport) < 100*time.Millisecond {
			return
		}
		lastReport = now
		out.send(map[string]any{
			"id": req.ID, "event": "progress", "done": done, "total": total,
		})
	}
	emit(true)
	for {
		if ctx.Err() != nil {
			_ = file.Close()
			cleanup()
			return 0, ctx.Err()
		}
		n, rerr := resp.Body.Read(buf)
		if n > 0 {
			stream.XORKeyStream(buf[:n], buf[:n])
			mac.write(buf[:n])
			if _, werr := file.Write(buf[:n]); werr != nil {
				_ = file.Close()
				cleanup()
				return 0, errf("SOURCE_LINK_INVALID", "来源链接无效", "写入暂存文件失败")
			}
			done += int64(n)
			emit(false)
		}
		if rerr == io.EOF {
			break
		}
		if rerr != nil {
			_ = file.Close()
			cleanup()
			if ctx.Err() != nil {
				return 0, ctx.Err()
			}
			return 0, errf("SOURCE_NETWORK", "网络连接失败", "MEGA 下载中断")
		}
	}
	if err := file.Close(); err != nil {
		cleanup()
		return 0, errf("SOURCE_LINK_INVALID", "来源链接无效", "暂存文件关闭失败")
	}
	if err := mac.verify(); err != nil {
		cleanup()
		return 0, errf("SOURCE_LINK_INVALID", "来源链接无效", "文件完整性校验失败")
	}
	if err := os.Rename(tmp, dest); err != nil {
		cleanup()
		return 0, errf("SOURCE_LINK_INVALID", "来源链接无效", "无法提交暂存文件")
	}
	if total == 0 {
		total = done
	}
	out.send(map[string]any{"id": req.ID, "event": "progress", "done": done, "total": total})
	return done, nil
}
