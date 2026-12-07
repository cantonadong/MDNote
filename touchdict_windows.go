package main

import (
	"context"
	"encoding/binary"
	"fmt"
	"time"
	"unsafe"

	"github.com/wailsapp/wails/v2/pkg/runtime"
	"golang.org/x/sys/windows"
)

func serveTouchDict(ctx context.Context) {
	user, err := windows.GetCurrentProcessToken().GetTokenUser()
	if err != nil {
		return
	}
	sd, err := windows.SecurityDescriptorFromString("D:P(A;;GA;;;" + user.User.Sid.String() + ")")
	if err != nil {
		return
	}
	sa := windows.SecurityAttributes{Length: uint32(unsafe.Sizeof(windows.SecurityAttributes{})), SecurityDescriptor: sd}
	name, _ := windows.UTF16PtrFromString(fmt.Sprintf("\\\\.\\pipe\\MDNote.TouchDict.%d", windows.GetCurrentProcessId()))
	pipe, err := windows.CreateNamedPipe(name, windows.PIPE_ACCESS_DUPLEX|windows.FILE_FLAG_FIRST_PIPE_INSTANCE, windows.PIPE_REJECT_REMOTE_CLIENTS, 1, 8192, 8, 0, &sa)
	if err != nil {
		return
	}
	defer windows.CloseHandle(pipe)
	for id := uint64(1); ; id++ {
		err := windows.ConnectNamedPipe(pipe, nil)
		if err != nil && err != windows.ERROR_PIPE_CONNECTED {
			return
		}
		reply := touchDictSelection(ctx, pipe, fmt.Sprint(id))
		packet := binary.LittleEndian.AppendUint32(nil, uint32(len(reply)))
		packet = append(packet, reply...)
		var written uint32
		if windows.WriteFile(pipe, packet, &written, nil) == nil {
			_ = windows.FlushFileBuffers(pipe)
		}
		_ = windows.DisconnectNamedPipe(pipe)
	}
}

func touchDictSelection(ctx context.Context, pipe windows.Handle, id string) string {
	var pointBytes [8]byte
	var read uint32
	if windows.ReadFile(pipe, pointBytes[:], &read, nil) != nil || read != uint32(len(pointBytes)) {
		return "{}"
	}
	hwnd, _, _ := foregroundUser32.NewProc("GetForegroundWindow").Call()
	var pid uint32
	foregroundUser32.NewProc("GetWindowThreadProcessId").Call(hwnd, uintptr(unsafe.Pointer(&pid)))
	if pid != windows.GetCurrentProcessId() {
		return "{}"
	}
	result := make(chan string, 1)
	cancel := runtime.EventsOn(ctx, "touchdict:selection", func(data ...interface{}) {
		if len(data) != 2 || data[0] != id {
			return
		}
		if text, ok := data[1].(string); ok && len(text) <= 8188 {
			select {
			case result <- text:
			default:
			}
		}
	})
	defer cancel()
	runtime.EventsEmit(ctx, "touchdict:position", id)
	timer := time.NewTimer(350 * time.Millisecond)
	defer timer.Stop()
	select {
	case text := <-result:
		return text
	case <-timer.C:
		return "{}"
	}
}
