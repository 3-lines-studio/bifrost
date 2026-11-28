package dochtml

import (
	"bytes"
	"encoding/json"
	"errors"
	"html"
	"io"
	"strings"

	"github.com/3-lines-studio/bifrost/internal/protocol"
	"github.com/3-lines-studio/bifrost/internal/view"
)

const (
	// AssetPrefix is the HTTP prefix under which built assets are served.
	AssetPrefix = "/_bifrost/"
	// DevPrefix is the HTTP prefix under which the Vite development server is
	// proxied during development. It is Vite's base path, so proxied request
	// paths pass through unchanged.
	DevPrefix = "/_bifrost/dev/"
	// defaultDocumentOpen is the open tag for the default English document.
	defaultDocumentOpen = `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">`
)

// Shell is an immutable HTML document shell for one client asset set. The
// streaming runtime uses WritePreamble and WriteSuffix around body frames;
// the build command uses Render to assemble a complete static document.
type Shell struct {
	navigationBuild string
	afterHead       string
	entryURL        string
	suffixBefore    string
	suffixAfter     string
}

// NormalizeAssetBase validates and normalizes an optional external asset base
// URL (such as https://cdn.example.com) used to prefix /_bifrost/dist/ URLs.
func NormalizeAssetBase(value string) (string, error) {
	value = strings.TrimSpace(value)
	if value == "" {
		return "", nil
	}
	if !strings.HasPrefix(value, "https://") && !strings.HasPrefix(value, "http://") && !strings.HasPrefix(value, "/") {
		return "", errors.New("bifrost: asset base must start with https://, http://, or /")
	}
	if strings.ContainsAny(value, " \t\r\n\"'<>?#") {
		return "", errors.New("bifrost: asset base contains an invalid character")
	}
	return strings.TrimRight(value, "/"), nil
}

// NewShell builds the shell for the given client assets.
func NewShell(assets protocol.AssetSet, fw view.Framework) (Shell, error) {
	return NewShellWithBase(assets, fw, "")
}

// NewShellWithBase builds the shell for the given client assets using an
// optional normalized external asset base (e.g. "https://cdn.example.com").
func NewShellWithBase(assets protocol.AssetSet, fw view.Framework, assetBase string) (Shell, error) {
	if assets.Entry.Path == "" {
		return Shell{}, errors.New("bifrost: missing client entry")
	}
	var after strings.Builder
	for _, style := range assets.Styles {
		after.WriteString(`<link rel="stylesheet" href="`)
		after.WriteString(html.EscapeString(FrontendAssetURLWithBase(style.Path, assetBase)))
		after.WriteString(`">`)
	}
	for _, imported := range assets.Imports {
		after.WriteString(`<link rel="modulepreload" fetchpriority="low" href="`)
		after.WriteString(html.EscapeString(FrontendAssetURLWithBase(imported.Path, assetBase)))
		after.WriteString(`">`)
	}
	entryURL := FrontendAssetURLWithBase(assets.Entry.Path, assetBase)
	if strings.HasPrefix(entryURL, DevPrefix) {
		after.WriteString(fw.Preamble(DevPrefix))
		after.WriteString(`<script type="module" src="` + html.EscapeString(DevPrefix+"@vite/client") + `"></script>`)
	}
	after.WriteString(fw.HydrationScript())
	after.WriteString(`<link rel="modulepreload" fetchpriority="low" href="`)
	after.WriteString(html.EscapeString(entryURL))
	after.WriteString(`"></head><body><div id="app">`)

	escapedEntry := html.EscapeString(entryURL)
	return Shell{
		afterHead:    after.String(),
		entryURL:     escapedEntry,
		suffixBefore: `</div><script id="__BIFROST_PROPS__" type="application/json">`,
		suffixAfter:  `</script><script type="module" src="` + escapedEntry + `"></script></body></html>`,
	}, nil
}

// FrontendAssetURL converts a build artifact path into a browser URL. Root-
// relative URLs pass through for the proxied Vite development server, and
// absolute URLs pass through for external development servers.
func FrontendAssetURL(value string) string {
	return FrontendAssetURLWithBase(value, "")
}

// FrontendAssetURLWithBase converts a build artifact path into a browser URL,
// prepending assetBase when non-empty.
func FrontendAssetURLWithBase(value, assetBase string) string {
	if strings.HasPrefix(value, "/") || strings.HasPrefix(value, "http://") || strings.HasPrefix(value, "https://") {
		return value
	}
	if assetBase != "" {
		return assetBase + AssetPrefix + value
	}
	return AssetPrefix + value
}

// Open writes the opening tags for a document with the given attributes.
func Open(document protocol.DocumentAttributes) string {
	var result strings.Builder
	result.WriteString(`<!doctype html><html lang="`)
	result.WriteString(html.EscapeString(document.Lang))
	result.WriteByte('"')
	if document.Class != "" {
		result.WriteString(` class="`)
		result.WriteString(html.EscapeString(document.Class))
		result.WriteByte('"')
	}
	if document.Dir != "" {
		result.WriteString(` dir="`)
		result.WriteString(html.EscapeString(document.Dir))
		result.WriteByte('"')
	}
	result.WriteString(`><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">`)
	return result.String()
}

// WritePreamble writes the document opening, dynamic head, and the fixed
// head/body transition.
func (s Shell) WritePreamble(w io.Writer, head []byte, document protocol.DocumentAttributes) error {
	opening := defaultDocumentOpen
	if document.Lang != "en" || document.Class != "" || document.Dir != "" {
		opening = Open(document)
	}
	if _, err := io.WriteString(w, opening); err != nil {
		return err
	}
	if s.navigationBuild != "" {
		if _, err := io.WriteString(w, `<meta name="bifrost-build" content="`+html.EscapeString(s.navigationBuild)+`" data-document-class="`+html.EscapeString(document.Class)+`"><meta name="bifrost-head-start">`); err != nil {
			return err
		}
	}
	if len(head) > 0 {
		if _, err := w.Write(head); err != nil {
			return err
		}
	}
	if s.navigationBuild != "" {
		if _, err := io.WriteString(w, `<meta name="bifrost-head-end">`); err != nil {
			return err
		}
	}
	after := s.afterHead
	if document.Nonce != "" && strings.Contains(after, "<script") {
		after = strings.ReplaceAll(after, "<script", `<script nonce="`+html.EscapeString(document.Nonce)+`"`)
	}
	_, err := io.WriteString(w, after)
	return err
}

// WriteSuffix writes the closing body and hydration scripts.
func (s Shell) WriteSuffix(w io.Writer, props json.RawMessage) error {
	return s.WriteSuffixWithNonce(w, props, "")
}

// WriteSuffixWithNonce writes the closing body and hydration scripts, adding a
// CSP nonce attribute to emitted script tags when nonce is non-empty.
func (s Shell) WriteSuffixWithNonce(w io.Writer, props json.RawMessage, nonce string) error {
	if s.suffixBefore == "" || s.suffixAfter == "" {
		return errors.New("bifrost: invalid document shell")
	}
	if nonce == "" {
		if _, err := io.WriteString(w, s.suffixBefore); err != nil {
			return err
		}
		if _, err := w.Write(props); err != nil {
			return err
		}
		_, err := io.WriteString(w, s.suffixAfter)
		return err
	}
	escapedNonce := html.EscapeString(nonce)
	if _, err := io.WriteString(w, `</div><script nonce="`+escapedNonce+`" id="__BIFROST_PROPS__" type="application/json">`); err != nil {
		return err
	}
	if _, err := w.Write(props); err != nil {
		return err
	}
	_, err := io.WriteString(w, `</script><script nonce="`+escapedNonce+`" type="module" src="`+s.entryURL+`"></script></body></html>`)
	return err
}

// Render assembles a complete document from pre-rendered head and body bytes.
func (s Shell) Render(w io.Writer, head, body []byte, props json.RawMessage, document protocol.DocumentAttributes) error {
	if err := s.WritePreamble(w, head, document); err != nil {
		return err
	}
	if len(body) > 0 {
		if _, err := w.Write(body); err != nil {
			return err
		}
	}
	return s.WriteSuffixWithNonce(w, props, document.Nonce)
}

// ClientDocument assembles a mount-only document with empty props.
func (s Shell) ClientDocument(props json.RawMessage) ([]byte, error) {
	var output bytes.Buffer
	if err := s.Render(&output, nil, nil, props, protocol.DocumentAttributes{Lang: "en"}); err != nil {
		return nil, err
	}
	return output.Bytes(), nil
}

func (s Shell) WithNavigation(build string) Shell {
	s.navigationBuild = build
	return s
}
