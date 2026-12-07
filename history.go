package main

import (
	"fmt"
	"os"
	"path"
	"path/filepath"
	"sort"
	"strings"
	"sync"
	"time"
)

// Local safety net. Whenever sync or an editor save is about to replace or
// remove note content, the bytes being replaced are first copied into
// <exe dir>/history, which lives outside the synced root and is never
// uploaded. Whichever computer causes a bad overwrite (for example an
// always-on office PC pushing a stale copy), every machine that receives it
// still holds the previous version locally. Every sync action is also
// appended to <exe dir>/sync.log so an incident can be traced afterwards.

const (
	historyMaxFileBytes = 8 << 20
	historyKeepMin      = 20  // always keep at least this many per note
	historyKeepMax      = 200 // never keep more than this many per note
	historyKeepAge      = 90 * 24 * time.Hour
	syncLogMaxBytes     = 2 << 20
)

// Tests point these somewhere disposable.
var (
	historyDirOverride string
	syncLogOverride    string
)

func exeSideDir() (string, error) {
	exePath, err := os.Executable()
	if err != nil {
		return "", err
	}
	return filepath.Dir(exePath), nil
}

func historyDir() (string, error) {
	if historyDirOverride != "" {
		return historyDirOverride, nil
	}
	dir, err := exeSideDir()
	if err != nil {
		return "", err
	}
	return filepath.Join(dir, "history"), nil
}

// historyRel names a note inside the history folder: its root-relative path
// for notes under the root, otherwise "_external/<drive>/<path>".
func historyRel(filePath string) string {
	if s, err := loadSettings(); err == nil && s.RootDir != "" {
		if rel, err := filepath.Rel(effectiveRoot(s), filePath); err == nil && rel != ".." && !strings.HasPrefix(rel, ".."+string(filepath.Separator)) && !filepath.IsAbs(rel) {
			return filepath.ToSlash(rel)
		}
	}
	abs, err := filepath.Abs(filePath)
	if err != nil {
		abs = filePath
	}
	vol := filepath.VolumeName(abs)
	rest := strings.TrimPrefix(abs, vol)
	vol = strings.NewReplacer(":", "", `\`, "_", "/", "_").Replace(vol)
	return path.Join("_external", vol, filepath.ToSlash(rest))
}

// saveHistory keeps one snapshot of data for relPath. Identical content that
// is already kept is not stored twice. Empty content is not worth a snapshot.
func saveHistory(relPath string, data []byte, reason string) error {
	return saveHistoryEvery(relPath, data, reason, 0)
}

// historySaveInterval spaces out snapshots taken before editor saves, which
// with autosave happen every few seconds while typing. Sync-driven snapshots
// are never spaced out.
const historySaveInterval = 10 * time.Minute

// snapshotBeforeSave keeps the on-disk version an editor save is about to
// replace. Called with noteFilesMu held.
func snapshotBeforeSave(filePath string, current []byte) error {
	return saveHistoryEvery(historyRel(filePath), current, "before-save", historySaveInterval)
}

func saveHistoryEvery(relPath string, data []byte, reason string, every time.Duration) error {
	if len(data) == 0 || len(data) > historyMaxFileBytes {
		return nil
	}
	base, err := historyDir()
	if err != nil {
		return err
	}
	clean := path.Clean("/" + relPath)[1:]
	if clean == "" {
		return fmt.Errorf("invalid history path %q", relPath)
	}
	dir := filepath.Join(base, filepath.FromSlash(clean))
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return err
	}
	ext := path.Ext(clean)
	hash := contentHash(data)[:12]
	now := time.Now()
	entries, _ := os.ReadDir(dir)
	newest := ""
	for _, e := range entries {
		if strings.HasSuffix(e.Name(), "-"+hash+ext) {
			return nil
		}
		if !strings.HasPrefix(e.Name(), ".") && e.Name() > newest {
			newest = e.Name()
		}
	}
	if every > 0 && len(newest) >= 15 {
		if t, err := time.ParseInLocation("20060102-150405", newest[:15], time.Local); err == nil && now.Sub(t) < every {
			return nil
		}
	}
	name := now.Format("20060102-150405") + "-" + reason + "-" + hash + ext
	tmp, err := os.CreateTemp(dir, ".snapshot-*.tmp")
	if err != nil {
		return err
	}
	defer os.Remove(tmp.Name())
	if _, err := tmp.Write(data); err != nil {
		tmp.Close()
		return err
	}
	if err := tmp.Close(); err != nil {
		return err
	}
	if err := os.Rename(tmp.Name(), filepath.Join(dir, name)); err != nil {
		return err
	}
	pruneHistory(dir)
	return nil
}

// pruneHistory drops snapshots beyond historyKeepMax, and those older than
// historyKeepAge once at least historyKeepMin newer ones remain.
func pruneHistory(dir string) {
	entries, err := os.ReadDir(dir)
	if err != nil {
		return
	}
	var names []string
	for _, e := range entries {
		if !e.IsDir() && !strings.HasPrefix(e.Name(), ".") {
			names = append(names, e.Name())
		}
	}
	sort.Sort(sort.Reverse(sort.StringSlice(names))) // newest first: names start with a timestamp
	cutoff := time.Now().Add(-historyKeepAge).Format("20060102-150405")
	for i, name := range names {
		if i < historyKeepMin {
			continue
		}
		if i >= historyKeepMax || name[:min(len(name), 15)] < cutoff {
			os.Remove(filepath.Join(dir, name))
		}
	}
}

var syncLogMu sync.Mutex

func syncLogPath() (string, error) {
	if syncLogOverride != "" {
		return syncLogOverride, nil
	}
	dir, err := exeSideDir()
	if err != nil {
		return "", err
	}
	return filepath.Join(dir, "sync.log"), nil
}

func shortHash(data []byte) string {
	if data == nil {
		return "-"
	}
	return contentHash(data)[:12]
}

// logSync appends one line to sync.log; logging never fails a sync.
func logSync(action, relPath string, before, after []byte, detail string) {
	syncLogMu.Lock()
	defer syncLogMu.Unlock()
	p, err := syncLogPath()
	if err != nil {
		return
	}
	if info, err := os.Stat(p); err == nil && info.Size() > syncLogMaxBytes {
		os.Rename(p, p+".1")
	}
	f, err := os.OpenFile(p, os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o644)
	if err != nil {
		return
	}
	defer f.Close()
	line := fmt.Sprintf("%s\t%s\t%s\t%s -> %s", time.Now().Format(time.RFC3339), action, relPath, shortHash(before), shortHash(after))
	if detail != "" {
		line += "\t" + detail
	}
	fmt.Fprintln(f, line)
}
