//go:build !windows

package main

import (
	"errors"
	"io/fs"
	"os"
	"path/filepath"
	"syscall"
	"testing"
)

func TestPruneStaleDevelopmentFilesRemovesUnlockedRuns(t *testing.T) {
	base := t.TempDir()
	stale := "bifrost-dev-1111111111111111"
	live := "bifrost-dev-2222222222222222"
	current := "bifrost-dev-3333333333333333"
	orphan := "bifrost-dev-4444444444444444"
	for _, root := range []string{filepath.Join(base, stale+"-1234"), filepath.Join(base, orphan)} {
		if err := os.MkdirAll(root, 0o700); err != nil {
			t.Fatal(err)
		}
	}
	if err := os.WriteFile(filepath.Join(base, stale+".lock"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	liveLock, err := os.OpenFile(filepath.Join(base, live+".lock"), os.O_CREATE|os.O_RDWR, 0o600)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = liveLock.Close() }()
	if err := syscall.Flock(int(liveLock.Fd()), syscall.LOCK_EX|syscall.LOCK_NB); err != nil {
		t.Fatal(err)
	}

	pruneStaleDevelopmentFiles(base, current+".lock")

	for _, removed := range []string{filepath.Join(base, stale+".lock"), filepath.Join(base, stale+"-1234")} {
		if _, err := os.Stat(removed); !errors.Is(err, fs.ErrNotExist) {
			t.Fatalf("%s survived: %v", removed, err)
		}
	}
	for _, kept := range []string{filepath.Join(base, live+".lock"), filepath.Join(base, orphan)} {
		if _, err := os.Stat(kept); err != nil {
			t.Fatalf("%s was removed: %v", kept, err)
		}
	}
}

func TestAppRouterViewStampTracksStructureAndExportsOnly(t *testing.T) {
	t.Cleanup(func() { useFramework(t.TempDir()) })
	root := t.TempDir()
	page := filepath.Join(root, "page.tsx")
	if err := os.WriteFile(page, []byte("export default function Page() { return <h1>A</h1> }\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	first, err := appRouterViewStamp(root)
	if err != nil {
		t.Fatal(err)
	}
	// Editing JSX body without changing exports must keep stamp identical (Vite HMR handles it).
	if err := os.WriteFile(page, []byte("export default function Page() { return <h1>B</h1> }\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	second, err := appRouterViewStamp(root)
	if err != nil {
		t.Fatal(err)
	}
	if first != second {
		t.Fatalf("plain JSX edit changed App Router view stamp: %q != %q", first, second)
	}
	// Adding metadata export must change stamp so Go regenerates the view wrapper.
	if err := os.WriteFile(page, []byte("export const metadata = { title: 'Hi' }\nexport default function Page() { return <h1>B</h1> }\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	third, err := appRouterViewStamp(root)
	if err != nil {
		t.Fatal(err)
	}
	if third == second {
		t.Fatal("adding metadata export did not change App Router view stamp")
	}
	// Adding a new route page must also change stamp.
	about := filepath.Join(root, "about", "page.tsx")
	if err := os.MkdirAll(filepath.Dir(about), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(about, []byte("export default function Page() { return null }\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	fourth, err := appRouterViewStamp(root)
	if err != nil {
		t.Fatal(err)
	}
	if fourth == third {
		t.Fatal("adding a new page did not change App Router view stamp")
	}
}
