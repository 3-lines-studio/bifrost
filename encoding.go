package bifrost

import (
	"strconv"
	"strings"

	"github.com/3-lines-studio/bifrost/internal/protocol"
)

// negotiateEncoding returns the representation to serve and its encoding name,
// empty when the client has to take the identity artifact. It avoids heap
// allocations on the hot request path.
func negotiateEncoding(header string, identity protocol.FileRef, encoded map[string]protocol.FileRef) (protocol.FileRef, string) {
	if len(encoded) == 0 || header == "" {
		return identity, ""
	}
	brQ, gzipQ := parseKnownEncodings(header)
	best := ""
	bestQ := 0.0
	if _, ok := encoded["br"]; ok && brQ > bestQ {
		best = "br"
		bestQ = brQ
	}
	if _, ok := encoded["gzip"]; ok && gzipQ > bestQ {
		best = "gzip"
		bestQ = gzipQ
	}
	if best == "" {
		return identity, ""
	}
	return encoded[best], best
}

// acceptsGzip reports whether an Accept-Encoding header accepts gzip with a
// positive quality value, without heap allocations.
func acceptsGzip(header string) bool {
	if header == "" {
		return false
	}
	_, gzipQ := parseKnownEncodings(header)
	return gzipQ > 0
}

func parseKnownEncodings(header string) (brQ, gzipQ float64) {
	brSeen := false
	gzipSeen := false
	wildQ := 0.0
	rest := header
	for rest != "" {
		part, next, found := strings.Cut(rest, ",")
		if found {
			rest = next
		} else {
			rest = ""
		}
		token, quality := parseEncodingToken(part)
		switch {
		case token == "":
			continue
		case strings.EqualFold(token, "br"):
			brQ = quality
			brSeen = true
		case strings.EqualFold(token, "gzip") || strings.EqualFold(token, "x-gzip"):
			gzipQ = quality
			gzipSeen = true
		case token == "*":
			wildQ = quality
		}
	}
	if !brSeen && wildQ > 0 {
		brQ = wildQ
	}
	if !gzipSeen && wildQ > 0 {
		gzipQ = wildQ
	}
	return brQ, gzipQ
}

func parseEncodingToken(part string) (string, float64) {
	token, parameters, hasParams := strings.Cut(part, ";")
	token = strings.TrimSpace(token)
	if token == "" {
		return "", 0
	}
	if !hasParams {
		return token, 1.0
	}
	quality := 1.0
	for parameters != "" {
		parameter, next, found := strings.Cut(parameters, ";")
		if found {
			parameters = next
		} else {
			parameters = ""
		}
		name, value, hasEq := strings.Cut(strings.TrimSpace(parameter), "=")
		if !hasEq || !strings.EqualFold(strings.TrimSpace(name), "q") {
			continue
		}
		parsed, err := strconv.ParseFloat(strings.TrimSpace(value), 64)
		if err != nil {
			return "", 0
		}
		quality = parsed
	}
	return token, quality
}
