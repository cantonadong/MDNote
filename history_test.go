package main

import (
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

// useTempHistory points history snapshots and sync.log at a disposable dir.
func useTempHistory(t *testing.T) string {
	t.Helper()
	dir := t.TempDir()
	historyDirOverride = filepath.Join(dir, "history")
	syncLogOverride = filepath.Join(dir, "sync.log")
	t.Cleanup(func() {
		historyDirOverride = ""
		syncLogOverride = ""
	})
	return dir
}

// historyContents returns every snapshot's content kept for relPath.
func historyContents(t *testing.T, relPath string) []string {
	t.Helper()
	entries, err := os.ReadDir(filepath.Join(historyDirOverride, filepath.FromSlash(relPath)))
	if os.IsNotExist(err) {
		return nil
	}
	if err != nil {
		t.Fatal(err)
	}
	var out []string
	for _, e := range entries {
		data, err := os.ReadFile(filepath.Join(historyDirOverride, filepath.FromSlash(relPath), e.Name()))
		if err != nil {
			t.Fatal(err)
		}
		out = append(out, string(data))
	}
	return out
}

func containsString(list []string, want string) bool {
	for _, s := range list {
		if s == want {
			return true
		}
	}
	return false
}

func TestHistory_DownloadKeepsReplacedLocalVersion(t *testing.T) {
	dir := useTempHistory(t)
	url, remoteDir := startTestWebDAV(t)
	s := testSettings(t, url)
	writeLocal(t, s, "hist-download.md", "home version")
	if r := performSync(s); !r.Success {
		t.Fatalf("initial sync failed: %+v", r)
	}
	if err := os.WriteFile(filepath.Join(remoteDir, "MDNote", "hist-download.md"), []byte("other computer version"), 0o644); err != nil {
		t.Fatal(err)
	}
	if r := performSync(s); !r.Success {
		t.Fatalf("sync failed: %+v", r)
	}
	if got, _ := readLocal(t, s, "hist-download.md"); got != "other computer version" {
		t.Fatalf("expected cloud version locally, got %q", got)
	}
	if !containsString(historyContents(t, "hist-download.md"), "home version") {
		t.Fatal("replaced local version was not kept in history")
	}
	log, _ := os.ReadFile(filepath.Join(dir, "sync.log"))
	if !strings.Contains(string(log), "download\thist-download.md") {
		t.Fatalf("download not logged:\n%s", log)
	}
}

func TestHistory_UploadKeepsReplacedCloudVersion(t *testing.T) {
	useTempHistory(t)
	url, remoteDir := startTestWebDAV(t)
	s := testSettings(t, url)
	writeLocal(t, s, "hist-upload.md", "cloud version")
	if r := performSync(s); !r.Success {
		t.Fatalf("initial sync failed: %+v", r)
	}
	writeLocal(t, s, "hist-upload.md", "shorter")
	if r := performSync(s); !r.Success {
		t.Fatalf("sync failed: %+v", r)
	}
	if got, _ := readRemote(t, remoteDir, "hist-upload.md"); got != "shorter" {
		t.Fatalf("expected upload, cloud has %q", got)
	}
	if !containsString(historyContents(t, "hist-upload.md"), "cloud version") {
		t.Fatal("replaced cloud version was not kept in history")
	}
}

func TestHistory_CloudDeletionKeepsLocalCopy(t *testing.T) {
	useTempHistory(t)
	url, remoteDir := startTestWebDAV(t)
	s := testSettings(t, url)
	writeLocal(t, s, "hist-delete.md", "deleted elsewhere")
	if r := performSync(s); !r.Success {
		t.Fatalf("initial sync failed: %+v", r)
	}
	if err := os.Remove(filepath.Join(remoteDir, "MDNote", "hist-delete.md")); err != nil {
		t.Fatal(err)
	}
	if r := performSync(s); !r.Success {
		t.Fatalf("sync failed: %+v", r)
	}
	if _, ok := readLocal(t, s, "hist-delete.md"); ok {
		t.Fatal("expected local deletion")
	}
	if !containsString(historyContents(t, "hist-delete.md"), "deleted elsewhere") {
		t.Fatal("deleted local version was not kept in history")
	}
}

func TestHistory_EditorSaveKeepsPreviousVersionAtMostEveryInterval(t *testing.T) {
	useTempHistory(t)
	note := filepath.Join(t.TempDir(), "note.md")
	if err := os.WriteFile(note, []byte("long original text"), 0o644); err != nil {
		t.Fatal(err)
	}
	a := &App{}
	if _, err := a.WriteFileChecked(note, "short", "long original text"); err != nil {
		t.Fatal(err)
	}
	if _, err := a.WriteFileChecked(note, "short again", "short"); err != nil {
		t.Fatal(err)
	}
	var kept []string
	filepath.WalkDir(historyDirOverride, func(p string, d os.DirEntry, err error) error {
		if err == nil && !d.IsDir() {
			data, _ := os.ReadFile(p)
			kept = append(kept, string(data))
		}
		return nil
	})
	if len(kept) != 1 || kept[0] != "long original text" {
		t.Fatalf("expected exactly the original version kept, got %q", kept)
	}
}

func TestHistory_PruneKeepsNewestUpToMax(t *testing.T) {
	dir := t.TempDir()
	for i := 0; i < historyKeepMax+5; i++ {
		os.WriteFile(filepath.Join(dir, fmt.Sprintf("20990101-%06d-x-h.md", i)), []byte("x"), 0o644)
	}
	pruneHistory(dir)
	entries, _ := os.ReadDir(dir)
	if len(entries) != historyKeepMax {
		t.Fatalf("expected %d snapshots, got %d", historyKeepMax, len(entries))
	}
	if entries[0].Name() != "20990101-000005-x-h.md" {
		t.Fatalf("oldest snapshots should be pruned first, first left is %s", entries[0].Name())
	}
}
