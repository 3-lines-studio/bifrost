// Package bifrost serves Vite-built React, SolidJS, and Svelte pages through
// the standard Go net/http stack. Vite owns frontend builds and development;
// Bun executes streaming SSR; Go owns server behavior.
//
// Most applications should use the file-based App Router under app/, scaffolded
// with "bifrost init". In an App Router project you write app/**/page.tsx (or
// page.svelte), page.go, route.go, middleware.go, and optional server.go
// instead of wiring routes in main.go; the bifrost CLI generates the server
// entrypoint automatically.
//
// New, Config, Route, Server, Static, and Client are the low-level programmatic
// runtime API targeted by the App Router code generator and advanced custom
// host embeddings (such as Wails).
package bifrost
