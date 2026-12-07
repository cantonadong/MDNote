package main

import (
	"bufio"
	"fmt"
	"net"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	"golang.org/x/sys/windows"
)

// Loopback-only port used to detect an already-running instance and forward
// a file path to it. A plain TCP listener is simpler than a Windows named
// pipe (no extra dependency) and doesn't trigger firewall prompts since it
// never binds anything but 127.0.0.1.
const singleInstanceAddr = "127.0.0.1:57391"

// acquireSingleInstance tries to become the one running instance. If the
// port is already held by an earlier launch, initialFile (if any) is
// forwarded to it instead and ok is false, telling main() to exit
// immediately rather than opening a second, blank window.
func acquireSingleInstance(initialFile string) (ln net.Listener, ok bool) {
	// Two instances sharing one config.ini, syncstate.json and notes root
	// race each other's saves and sync records. The port alone does not stop
	// a second copy started from another Windows account or a sandbox, so an
	// exclusive lock file next to the shared state is required as well.
	if !acquireStateLock() {
		forwardToRunningInstance(initialFile)
		return nil, false
	}
	l, err := net.Listen("tcp", singleInstanceAddr)
	if err != nil {
		forwardToRunningInstance(initialFile)
		return nil, false
	}
	return l, true
}

// stateLock stays open for the life of the process; Windows releases it
// when the process exits, even after a crash or a forced kill.
var stateLock windows.Handle

func acquireStateLock() bool {
	exePath, err := os.Executable()
	if err != nil {
		return true
	}
	p, err := windows.UTF16PtrFromString(filepath.Join(filepath.Dir(exePath), "MDNote.lock"))
	if err != nil {
		return true
	}
	h, err := windows.CreateFile(p, windows.GENERIC_READ|windows.GENERIC_WRITE, 0, nil,
		windows.OPEN_ALWAYS, windows.FILE_ATTRIBUTE_HIDDEN, 0)
	if err != nil {
		// Held by another instance. Any other failure (for example a
		// read-only folder) must not stop MDNote from starting.
		return err != windows.ERROR_SHARING_VIOLATION
	}
	stateLock = h
	return true
}

// forwardToRunningInstance always pokes the running instance so a plain
// relaunch (double-clicking the exe again, no file) still brings its window
// forward instead of doing nothing; path may be "" for that case.
func forwardToRunningInstance(path string) {
	conn, err := net.DialTimeout("tcp", singleInstanceAddr, 500*time.Millisecond)
	if err != nil {
		return
	}
	defer conn.Close()
	// Explorer gives this newly launched process foreground permission.
	// Transfer it to the existing process before asking it to show its window.
	// A deadline also keeps forwarding compatible with older instances that
	// do not send their PID and only wait for a file path.
	conn.SetReadDeadline(time.Now().Add(500 * time.Millisecond))
	pidLine, err := bufio.NewReader(conn).ReadString('\n')
	if err == nil {
		if pid, err := strconv.ParseUint(strings.TrimSpace(pidLine), 10, 32); err == nil && pid != 0 {
			windows.NewLazySystemDLL("user32.dll").NewProc("AllowSetForegroundWindow").Call(uintptr(pid))
		}
	}
	conn.SetWriteDeadline(time.Now().Add(500 * time.Millisecond))
	fmt.Fprintf(conn, "%s\n", path)
}

// serveSingleInstance accepts pokes forwarded from later launches —
// double-clicking another .md file, or just relaunching the exe (empty
// path) — while this instance is already running, and hands each one to
// onFile. Runs until ln is closed at shutdown.
func serveSingleInstance(ln net.Listener, onFile func(string)) {
	for {
		conn, err := ln.Accept()
		if err != nil {
			return
		}
		go func() {
			defer conn.Close()
			conn.SetDeadline(time.Now().Add(2 * time.Second))
			if _, err := fmt.Fprintf(conn, "%d\n", os.Getpid()); err != nil {
				return
			}
			scanner := bufio.NewScanner(conn)
			if scanner.Scan() {
				onFile(scanner.Text())
			}
		}()
	}
}
