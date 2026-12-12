//go:build linux && arm64

package main

import (
	"bytes"
	"encoding/json"
	"flag"
	"image"
	"image/gif"
	"io"
	"log"
	"math"
	"net"
	"os"
	"os/signal"
	"path/filepath"
	"sync/atomic"
	"syscall"
	"time"
	"unsafe"
)

const (
	mailbox         = "/data/local/yajarvis-max/data/plugins-data/max-display-preview.json"
	nativeLease     = "/data/local/yajarvis-max/display/native-display.json"
	voiceSocket     = "@yajarvis-max-voice-level"
	pixels          = 24
	frameSize       = pixels * 3
	getScreenInfo   = 0x4600
	panDisplay      = 0x4606
	getSwitches     = 0x8004451b // EVIOCGSW(sizeof(uint32))
	muteSwitch      = 14
	presetDirectory = "/data/local/yajarvis-max/presets"
	screenWidth     = 25
	screenHeight    = 16
)

type dialogueEvent struct {
	Phase     string
	Timestamp int64
	Request   uint32
}

func readMessage(path string, target any) bool {
	fd, err := syscall.Open(path, syscall.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK|syscall.O_CLOEXEC, 0)
	if err != nil {
		return false
	}
	file := os.NewFile(uintptr(fd), path)
	defer file.Close()

	const limit = 1024
	stat, err := file.Stat()
	if err != nil || !stat.Mode().IsRegular() || stat.Size() > limit {
		return false
	}
	body, err := io.ReadAll(io.LimitReader(file, limit+1))
	if err != nil || len(body) > limit {
		return false
	}
	return json.Unmarshal(body, target) == nil
}

type indicatorState struct {
	Display  dialogueEvent
	Lighting struct {
		Screen     bool
		Ring       bool
		Brightness int
		Skin       string
	}
}

func readState(path string) indicatorState {
	var state indicatorState
	state.Lighting.Screen = true
	state.Lighting.Ring = true
	state.Lighting.Brightness = 100
	readMessage(path, &state)
	state.Lighting.Brightness = min(100, max(10, state.Lighting.Brightness))
	return state
}

func nativeShowing(path string, now time.Time, manualOnly bool) bool {
	if path == "" {
		return false
	}
	var lease struct {
		Until  int64
		Manual bool
	}
	if !readMessage(path, &lease) {
		return false
	}
	remaining := lease.Until - now.UnixMilli()
	return remaining > 0 && remaining <= 4000 && (!manualOnly || lease.Manual)
}

type voiceLevels struct {
	last       atomic.Int64
	expression atomic.Int64
}

func (voice *voiceLevels) receive(conn *net.UnixConn) {
	var packet [2]byte
	for {
		n, err := conn.Read(packet[:])
		if err != nil {
			return
		}
		if n != 1 {
			continue
		}
		now := time.Now().UnixMilli()
		switch {
		case packet[0] <= 3:
			voice.last.Store(now<<8 | int64(packet[0]))
		case packet[0] >= 16 && packet[0] <= 19:
			voice.expression.Store(now<<8 | int64(packet[0]-16))
		}
	}
}

func (voice *voiceLevels) mouth(now time.Time) int {
	last := voice.last.Load()
	age := now.UnixMilli() - (last >> 8)
	if age < 0 || age > 130 {
		return 0
	}
	return int(last & 255)
}

func (voice *voiceLevels) face(now time.Time) int {
	last := voice.expression.Load()
	age := now.UnixMilli() - (last >> 8)
	if age < 0 || age > 45000 {
		return 0
	}
	return int(last & 255)
}

func (event dialogueEvent) lifetime() time.Duration {
	switch event.Phase {
	case "listening":
		return 30 * time.Second
	case "thinking", "speaking":
		return 75 * time.Second
	default:
		return 0
	}
}

type frame [frameSize]byte

func animation(phase string, elapsed time.Duration) (color frame) {
	seconds := elapsed.Seconds()
	pulse := 0.45 + 0.55*(1-math.Cos(seconds*2*math.Pi/1.6))/2
	for pixel := 0; pixel < pixels; pixel++ {
		var blue, green, red float64
		switch phase {
		case "listening":
			blue, green = 75*pulse, 24*pulse
		case "thinking":
			head := int(seconds*18) % pixels
			distance := (head - pixel + pixels) % pixels
			glow := math.Max(0.08, 1-float64(distance)/7)
			blue, green = 46*glow, 80*glow
		case "speaking":
			blue, green, red = 70*pulse, 10*pulse, 57*pulse
		}
		color[pixel*3] = byte(blue)
		color[pixel*3+1] = byte(green)
		color[pixel*3+2] = byte(red)
	}
	return color
}

type framebuffer struct {
	fd                     int
	info                   [40]uint32 // Linux fb_var_screeninfo
	memory, original, last []byte
	active, yielded        bool
}

func ioctl(fd int, command uintptr, data unsafe.Pointer) error {
	_, _, errno := syscall.Syscall(syscall.SYS_IOCTL, uintptr(fd), command, uintptr(data))
	if errno != 0 {
		return errno
	}
	return nil
}

func (fb *framebuffer) drawRing(next []byte) (bool, error) {
	if fb.active && !bytes.Equal(fb.memory, fb.last) {
		// Native overlays have priority until the next dialogue event.
		fb.active, fb.yielded = false, true
	}
	if fb.yielded {
		return false, nil
	}
	return true, fb.draw(next)
}

func (fb *framebuffer) draw(next []byte) error {
	if !fb.active || !bytes.Equal(fb.memory, fb.last) {
		// Remember the latest native frame, including a clock updated mid-dialogue.
		copy(fb.original, fb.memory)
		fb.active = true
	}
	copy(fb.last, next)
	if bytes.Equal(fb.memory, next) {
		return nil
	}
	copy(fb.memory, next)
	return ioctl(fb.fd, panDisplay, unsafe.Pointer(&fb.info))
}

func (fb *framebuffer) release() error {
	if !fb.active {
		return nil
	}
	fb.active = false
	if !bytes.Equal(fb.memory, fb.last) || bytes.Equal(fb.memory, fb.original) {
		return nil
	}
	copy(fb.memory, fb.original)
	return ioctl(fb.fd, panDisplay, unsafe.Pointer(&fb.info))
}

func openFramebuffer(path string, width, height uint32) (*framebuffer, error) {
	fd, err := syscall.Open(path, syscall.O_RDWR|syscall.O_CLOEXEC, 0)
	if err != nil {
		return nil, err
	}
	fb := &framebuffer{fd: fd}
	if err := ioctl(fd, getScreenInfo, unsafe.Pointer(&fb.info)); err != nil {
		syscall.Close(fd)
		return nil, err
	}
	info := fb.info
	if info[0] != width || info[1] != height || info[2] != width ||
		info[6] != 24 || info[4] != 0 || info[5] != 0 {
		syscall.Close(fd)
		return nil, &os.PathError{Op: "validate framebuffer geometry", Path: path, Err: syscall.ENODEV}
	}
	size := int(width * height * 3)
	fb.memory, err = syscall.Mmap(fd, 0, size, syscall.PROT_READ|syscall.PROT_WRITE, syscall.MAP_SHARED)
	if err != nil {
		syscall.Close(fd)
		return nil, err
	}
	fb.original, fb.last = make([]byte, size), make([]byte, size)
	return fb, nil
}

func (fb *framebuffer) close() {
	if err := fb.release(); err != nil {
		log.Printf("restore framebuffer: %v", err)
	}
	syscall.Munmap(fb.memory)
	syscall.Close(fb.fd)
}

type screenFrame struct {
	until  time.Duration
	pixels []byte
}

func loadPreset(directory, phase string) ([]screenFrame, error) {
	path := filepath.Join(directory, phase+".gif")
	file, err := os.Open(path)
	if err != nil {
		return nil, err
	}
	defer file.Close()
	const limit = 24576
	g, err := gif.DecodeAll(io.LimitReader(file, limit))
	if err != nil {
		return nil, err
	}
	var frames []screenFrame
	var duration time.Duration
	for index, picture := range g.Image {
		if picture.Bounds() != image.Rect(0, 0, screenWidth, screenHeight) || g.Delay[index] < 1 {
			return nil, &os.PathError{Op: "validate preset frame", Path: path, Err: syscall.EINVAL}
		}
		pixels := make([]byte, screenWidth*screenHeight*3)
		for y := 0; y < screenHeight; y++ {
			for x := 0; x < screenWidth; x++ {
				r, g, b, _ := picture.At(x, y).RGBA()
				i := (y*screenWidth + x) * 3
				pixels[i], pixels[i+1], pixels[i+2] = byte(r>>8), byte(g>>8), byte(b>>8)
			}
		}
		duration += time.Duration(g.Delay[index]) * 10 * time.Millisecond
		frames = append(frames, screenFrame{duration, pixels})
	}
	return frames, nil
}

func screenAt(frames []screenFrame, elapsed time.Duration) []byte {
	elapsed %= frames[len(frames)-1].until
	for _, frame := range frames {
		if elapsed < frame.until {
			return frame.pixels
		}
	}
	return frames[0].pixels
}

type faceSet struct {
	presets map[string][]screenFrame
	faces   [4][4][]byte
}

func loadFaceSet(path string, classic bool) (*faceSet, error) {
	set := &faceSet{presets: make(map[string][]screenFrame)}
	for _, phase := range []string{"listening", "thinking"} {
		frames, err := loadPreset(path, phase)
		if err != nil {
			return nil, err
		}
		set.presets[phase] = frames
	}
	for expression, name := range []string{"mouth", "joy", "surprise", "empathy"} {
		for mouth := range set.faces[expression] {
			frames, err := loadPreset(path, name+"-"+string(rune('0'+mouth)))
			if err != nil {
				if expression == 0 || !classic {
					return nil, err
				}
				set.faces[expression][mouth] = set.faces[0][mouth]
				continue
			}
			set.faces[expression][mouth] = frames[0].pixels
		}
	}
	return set, nil
}

func run(path, lease, socket, assets string, check bool) error {
	ring, err := openFramebuffer("/dev/graphics/fb5", pixels, 1)
	if err != nil {
		return err
	}
	defer ring.close()
	screen, err := openFramebuffer("/dev/graphics/fb4", screenWidth, screenHeight)
	if err != nil {
		return err
	}
	defer screen.close()
	classic, err := loadFaceSet(assets, true)
	if err != nil {
		return err
	}
	themes := map[string]*faceSet{"classic": classic}
	for _, name := range []string{"mochi", "bubu", "niko", "lumi", "nova", "orbit", "retro", "aura"} {
		set, failed := loadFaceSet(filepath.Join(assets, "skins", name), false)
		if failed != nil {
			if check {
				return failed
			}
			log.Printf("screen skin %s unavailable: %v", name, failed)
			continue
		}
		themes[name] = set
	}

	input, err := syscall.Open("/dev/input/event0", syscall.O_RDONLY|syscall.O_CLOEXEC, 0)
	if err != nil {
		return err
	}
	defer syscall.Close(input)
	var switches uint32
	if err := ioctl(input, getSwitches, unsafe.Pointer(&switches)); err != nil {
		return err
	}
	if check {
		log.Printf("ring 24×1, screen 25×16, skins=%d, microphone muted=%t", len(themes), switches&(1<<muteSwitch) != 0)
		return nil
	}
	var voice voiceLevels
	conn, err := net.ListenUnixgram("unixgram", &net.UnixAddr{Name: socket, Net: "unixgram"})
	if err != nil {
		log.Printf("voice level unavailable: %v", err)
	} else {
		defer conn.Close()
		go voice.receive(conn)
	}

	stop := make(chan os.Signal, 1)
	signal.Notify(stop, syscall.SIGTERM, syscall.SIGINT)
	defer signal.Stop(stop)
	ticker := time.NewTicker(60 * time.Millisecond)
	defer ticker.Stop()
	const screenPoll = 4 * time.Millisecond
	screenTicker := time.NewTicker(screenPoll)
	screenTicker.Stop()
	var screenTick <-chan time.Time
	stopScreen := func() error {
		screenTicker.Stop()
		screenTick = nil
		return screen.release()
	}
	defer screenTicker.Stop()

	var event dialogueEvent
	var started time.Time
	var ringShown bool
	brightness := 100
	skin := classic
	dimmed := make([]byte, screenWidth*screenHeight*3)
	lastExpression := 0
	presetFrame := func() []byte {
		if event.Phase == "speaking" {
			now := time.Now()
			expression := voice.face(now)
			if expression != lastExpression {
				log.Printf("screen expression %s", []string{"neutral", "joy", "surprise", "empathy"}[expression])
				lastExpression = expression
			}
			return skin.faces[expression][voice.mouth(now)]
		}
		return screenAt(skin.presets[event.Phase], time.Since(started))
	}
	currentFrame := func() []byte {
		frame := presetFrame()
		if brightness == 100 || len(frame) != len(dimmed) {
			return frame
		}
		for i, pixel := range frame {
			dimmed[i] = byte(int(pixel) * brightness / 100)
		}
		return dimmed
	}
	for {
		select {
		case <-stop:
			return nil
		case <-screenTick:
			if err := screen.draw(currentFrame()); err != nil {
				return err
			}
		case <-ticker.C:
			state := readState(path)
			next := state.Display
			brightness = state.Lighting.Brightness
			selected := themes[state.Lighting.Skin]
			if selected == nil {
				selected = classic
			}
			if selected != skin {
				skin = selected
				log.Printf("screen skin %s", state.Lighting.Skin)
			}
			now := time.Now()
			changed := next != (dialogueEvent{}) && next != event
			if changed {
				event, started = next, now
				if next.Phase == "idle" {
					voice.expression.Store(0)
					lastExpression = 0
				}
				if now.UnixMilli()-event.Timestamp > 2500 {
					started = time.Time{}
				}
				ring.yielded = false
				ringShown = false
			}
			elapsed := now.Sub(started)
			if event.Timestamp > now.UnixMilli() || elapsed >= event.lifetime() {
				if err := ring.release(); err != nil {
					return err
				}
				if err := stopScreen(); err != nil {
					return err
				}
				continue
			}
			if err := ioctl(input, getSwitches, unsafe.Pointer(&switches)); err != nil {
				return err
			}
			if switches&(1<<muteSwitch) != 0 {
				if err := ring.release(); err != nil {
					return err
				}
				if err := stopScreen(); err != nil {
					return err
				}
				ring.yielded = true
				continue
			}
			color := animation(event.Phase, elapsed)
			var drawn bool
			if state.Lighting.Ring {
				drawn, err = ring.drawRing(color[:])
			} else {
				err = ring.release()
				ringShown = false
			}
			if err != nil {
				return err
			}
			if drawn && !ringShown {
				log.Printf("ring phase %s", event.Phase)
				ringShown = true
			}
			if !state.Lighting.Screen || (lease != "" && elapsed < 300*time.Millisecond && screenTick == nil) ||
				nativeShowing(lease, now, event.Phase == "speaking") {
				if err := stopScreen(); err != nil {
					return err
				}
				continue
			}
			if changed || screenTick == nil {
				if err := screen.draw(currentFrame()); err != nil {
					return err
				}
				screenTicker.Reset(screenPoll)
				screenTick = screenTicker.C
				log.Printf("screen phase %s", event.Phase)
			}
		}
	}
}

func main() {
	path := flag.String("events", mailbox, "dialogue event mailbox")
	lease := flag.String("native-lease", nativeLease, "firmware display ownership lease")
	socket := flag.String("voice-socket", voiceSocket, "live speech level socket")
	assets := flag.String("presets", presetDirectory, "display assets directory")
	check := flag.Bool("check", false, "validate devices without drawing")
	flag.Parse()
	if err := run(*path, *lease, *socket, *assets, *check); err != nil {
		log.Fatal(err)
	}
}
