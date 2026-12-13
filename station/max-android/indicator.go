//go:build linux && arm64

package main

import (
	"bytes"
	"encoding/json"
	"flag"
	"fmt"
	"image"
	"image/gif"
	"io"
	"log"
	"math"
	"net"
	"os"
	"os/signal"
	"path/filepath"
	"strconv"
	"strings"
	"sync/atomic"
	"syscall"
	"time"
	"unsafe"
)

const (
	mailbox         = "/data/local/yajarvis-max/data/plugins-data/max-display-preview.json"
	nativeLease     = "/data/local/yajarvis-max/display/native-display.json"
	voiceSocket     = "@yajarvis-max-voice-level"
	faceSocket      = "@yajarvis-max-current-face"
	pixels          = 24
	frameSize       = pixels * 3
	getScreenInfo   = 0x4600
	panDisplay      = 0x4606
	getSwitches     = 0x8004451b // EVIOCGSW(sizeof(uint32))
	muteSwitch      = 14
	presetDirectory = "/data/local/yajarvis-max/presets"
	screenWidth     = 25
	screenHeight    = 16
	wakeIntro       = 440 * time.Millisecond
)

type dialogueEvent struct {
	Phase     string
	Timestamp int64
	Request   uint32
	Source    string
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
		Screen          bool
		Ring            bool
		Brightness      int
		Skin            string
		MusicRing       bool   `json:"music_ring"`
		MusicPattern    string `json:"music_pattern"`
		MusicColor      string `json:"music_color"`
		MusicBrightness int    `json:"music_brightness"`
		MusicFlash      bool   `json:"music_flash"`
		MusicDance      bool   `json:"music_dance"`
	}
}

func readState(path string) indicatorState {
	var state indicatorState
	state.Lighting.Screen = true
	state.Lighting.Ring = true
	state.Lighting.Brightness = 100
	state.Lighting.MusicRing = true
	state.Lighting.MusicDance = true
	state.Lighting.MusicBrightness = 65
	readMessage(path, &state)
	state.Lighting.Brightness = min(100, max(10, state.Lighting.Brightness))
	state.Lighting.MusicBrightness = min(100, max(10, state.Lighting.MusicBrightness))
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
	music      atomic.Int64
}

type faceSnapshot struct {
	music  atomic.Bool
	pixels atomic.Pointer[[screenWidth * screenHeight]byte]
}

func (s *faceSnapshot) update(rgb []byte) {
	var frame [screenWidth * screenHeight]byte
	for i := range frame {
		frame[i] = rgb[i*3]
	}
	if previous := s.pixels.Load(); previous == nil || *previous != frame {
		s.pixels.Store(&frame)
	}
}

func (s *faceSnapshot) serve(listener *net.UnixListener) {
	for {
		conn, err := listener.AcceptUnix()
		if err != nil {
			return
		}
		_ = conn.SetWriteDeadline(time.Now().Add(150 * time.Millisecond))
		if s.music.Load() {
			_, _ = conn.Write([]byte{1})
		} else if frame := s.pixels.Load(); frame != nil {
			_, _ = conn.Write([]byte{0})
			_, _ = conn.Write(frame[:])
		}
		conn.Close()
	}
}

func (voice *voiceLevels) receive(conn *net.UnixConn) {
	var packet [2]byte
	for {
		n, err := conn.Read(packet[:])
		if err != nil {
			return
		}
		now := time.Now().UnixMilli()
		if n == 2 {
			voice.music.Store(now<<16 | int64(packet[1])<<8 | int64(packet[0]))
			continue
		}
		if n != 1 {
			continue
		}
		switch {
		case packet[0] <= 3:
			voice.last.Store(now<<8 | int64(packet[0]))
		case packet[0] >= 16 && packet[0] <= 20:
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
	if age < 0 || age > 120000 {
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

type musicRing struct {
	level, bass, peak float64
	lastSample        int64
	flashAt           time.Time
	bounceAt          time.Time
	beatPeriod        time.Duration
	beatCount         int
	travel            float64
	travelAt          time.Time
}

var musicColors = map[string][3]float64{
	"Голубой": {1, 0.53, 0.02}, "Фиолетовый": {1, 0.05, 0.48},
	"Розовый": {0.35, 0.04, 1}, "Красный": {0.02, 0.02, 1},
	"Янтарный": {0.01, 0.42, 1}, "Зелёный": {0.1, 1, 0.02},
	"Белый": {1, 1, 1},
}

func (music *musicRing) observe(now time.Time, sample int64, flashes bool) {
	if sample == music.lastSample {
		return
	}
	music.lastSample = sample
	level := float64(sample & 255)
	bass := float64((sample >> 8) & 255)
	music.peak = max(24, level, music.peak*0.98)
	music.level = max(level, music.level*0.66)
	interval := now.Sub(music.bounceAt)
	if bass >= max(1, music.bass*1.3) && interval >= 240*time.Millisecond {
		if interval >= 300*time.Millisecond && interval <= 800*time.Millisecond {
			music.beatPeriod = interval
		}
		music.beatCount++
		music.bounceAt = now
		if flashes && bass >= max(18, music.bass*1.65) && now.Sub(music.flashAt) >= 900*time.Millisecond {
			music.flashAt = now
		}
	}
	music.bass = 0.82*music.bass + 0.18*bass
}

// Keep the last beat through quiet passages when the assistant ducks the track.
func (music *musicRing) offset(now time.Time) (int, int) {
	period := music.beatPeriod
	if period == 0 {
		period = 500 * time.Millisecond
	}
	elapsed := now.Sub(music.bounceAt)
	if music.bounceAt.IsZero() || music.level < 0.5 || elapsed%period >= period*2/5 {
		return 0, 0
	}
	side := (music.beatCount + int(elapsed/period)) % 2
	return 2*side - 1, -1
}

func (music *musicRing) draw(now time.Time, pattern, color string, brightness int, flashes bool) (result frame) {
	intensity := float64(brightness) * 2.55
	if flashes && now.Sub(music.flashAt) < 90*time.Millisecond {
		for i := range result {
			result[i] = 255
		}
		return result
	}
	level := min(1, music.level/max(1, music.peak))
	// Advance the head, keeping it continuous across speed changes and the seam.
	beatAge := now.Sub(music.bounceAt)
	dt := min(0.1, now.Sub(music.travelAt).Seconds())
	boost := math.Exp(-beatAge.Seconds() / 0.18)
	music.travel = math.Mod(music.travel+dt*(6+4*level+14*boost), pixels)
	music.travelAt = now
	period := music.beatPeriod
	if period == 0 {
		period = 500 * time.Millisecond
	}
	waveProgress := math.Mod(beatAge.Seconds()/period.Seconds(), 1)
	waveRadius := waveProgress * (5 + 7*level)
	fixed, solid := musicColors[color]
	for pixel := 0; pixel < pixels; pixel++ {
		glow := 0.12 + 0.88*level
		switch pattern {
		case "Комета":
			trail := math.Mod(music.travel-float64(pixel)+pixels, pixels)
			glow = 0.06 + (0.65+0.29*level)*math.Exp(-trail/(1.7+2.6*level))
		case "Две волны":
			// Distance from LED 1 is measured both ways around the same circle.
			distance := float64(min(pixel, pixels-pixel))
			wave := math.Exp(-math.Pow((distance-waveRadius)/1.45, 2))
			glow = 0.09 + (0.3+0.61*level)*wave*(1-0.65*waveProgress)
		case "Фоновый свет":
			glow = 1
		}
		channels := fixed
		if !solid {
			huePeriod := int64(3400)
			if pattern == "Фоновый свет" {
				huePeriod = 14000
			}
			hue := float64(now.UnixMilli()%huePeriod)/float64(huePeriod) + float64(pixel)/pixels
			for i := range channels {
				wave := (1 + math.Cos(2*math.Pi*(hue+float64(i)/3))) / 2
				channels[i] = wave * wave
			}
		}
		for i, value := range channels {
			result[pixel*3+i] = byte(value * glow * intensity)
		}
	}
	return result
}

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

type ringOverlay struct {
	frame frame
	until time.Time
}

// Firmware writes to the ring framebuffer only reach LEDs attached to its trigger.
type ringLEDs struct {
	marker   string
	channels [frameSize]*os.File
	last     frame
	active   bool
	painted  bool
}

func ringChannelPath(index int, attribute string) string {
	color := [...]string{"blue", "green", "red"}[index%3]
	return fmt.Sprintf("/sys/class/leds/station2:%s:ring%d/%s", color, index/3+1, attribute)
}

func (leds *ringLEDs) open() error {
	if leds.active {
		return nil
	}
	if err := leds.restore(); err != nil {
		return err
	}
	for i := range leds.channels {
		trigger, err := os.ReadFile(ringChannelPath(i, "trigger"))
		if err != nil {
			return err
		}
		if !bytes.Contains(trigger, []byte("[led_ring_fb]")) {
			return fmt.Errorf("unexpected trigger on ring channel %d", i)
		}
	}
	if err := os.WriteFile(leds.marker, nil, 0600); err != nil {
		return err
	}
	for i := range leds.channels {
		if err := os.WriteFile(ringChannelPath(i, "trigger"), []byte("none\n"), 0); err != nil {
			_ = leds.restore()
			return err
		}
		f, err := os.OpenFile(ringChannelPath(i, "brightness"), os.O_WRONLY, 0)
		if err != nil {
			_ = leds.restore()
			return err
		}
		leds.channels[i] = f
	}
	clear(leds.last[:])
	leds.active = true
	leds.painted = false
	return nil
}

func (leds *ringLEDs) restore() error {
	leds.active = false
	for i, f := range leds.channels {
		if f != nil {
			f.Close()
			leds.channels[i] = nil
		}
	}
	if _, err := os.Stat(leds.marker); err != nil {
		if os.IsNotExist(err) {
			return nil
		}
		return err
	}
	var restoreErr error
	for i := range leds.channels {
		path := ringChannelPath(i, "trigger")
		if trigger, err := os.ReadFile(path); err == nil && bytes.Contains(trigger, []byte("[none]")) {
			// Don't leave the last music frame lit until the next firmware render.
			_ = os.WriteFile(ringChannelPath(i, "brightness"), []byte("0\n"), 0)
		}
		if err := os.WriteFile(path, []byte("led_ring_fb\n"), 0); err != nil {
			restoreErr = err
		}
	}
	if restoreErr != nil {
		return restoreErr
	}
	return os.Remove(leds.marker)
}

func (leds *ringLEDs) draw(next frame) error {
	scale := 255
	if data, err := os.ReadFile("/sys/class/backlight/fb5/brightness"); err == nil {
		if value, err := strconv.Atoi(strings.TrimSpace(string(data))); err == nil {
			scale = min(255, max(0, value))
		}
	}
	var text [5]byte
	for i, f := range leds.channels {
		level := byte(int(next[i]) * scale / 255)
		if leds.painted && level == leds.last[i] {
			continue
		}
		value := append(strconv.AppendInt(text[:0], int64(level), 10), '\n')
		if _, err := f.WriteAt(value, 0); err != nil {
			return err
		}
		leds.last[i] = level
	}
	leds.painted = true
	return nil
}

func (o *ringOverlay) showing(ring *framebuffer, now time.Time) bool {
	const settle = 700 * time.Millisecond
	if ring.active && !bytes.Equal(ring.memory, ring.last) {
		ring.active = false
		o.until = now.Add(settle)
		copy(o.frame[:], ring.memory)
	}
	if !o.until.IsZero() && !bytes.Equal(ring.memory, o.frame[:]) {
		o.until = now.Add(settle)
		copy(o.frame[:], ring.memory)
	}
	if now.Before(o.until) {
		return true
	}
	o.until = time.Time{}
	return false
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

func (fb *framebuffer) drawMusic(next frame) error {
	// A temporary firmware animation must not become the frame restored on stop.
	fb.yielded = false
	fb.active = true
	clear(fb.original)
	return fb.submit(next[:])
}

func (fb *framebuffer) draw(next []byte) error {
	if !fb.active || !bytes.Equal(fb.memory, fb.last) {
		// Remember the latest native frame, including a clock updated mid-dialogue.
		copy(fb.original, fb.memory)
		fb.active = true
	}
	return fb.submit(next)
}

func (fb *framebuffer) submit(next []byte) error {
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
	faces   [5][4][]byte
}

func loadFaceSet(path string, classic bool) (*faceSet, error) {
	set := &faceSet{presets: make(map[string][]screenFrame)}
	for _, phase := range []string{"listening", "thinking", "wake"} {
		frames, err := loadPreset(path, phase)
		if err != nil {
			if phase == "wake" && os.IsNotExist(err) {
				continue
			}
			return nil, err
		}
		set.presets[phase] = frames
	}
	for expression, name := range []string{"mouth", "joy", "surprise", "empathy", "anger"} {
		for mouth := range set.faces[expression] {
			frames, err := loadPreset(path, name+"-"+string(rune('0'+mouth)))
			if err != nil {
				if expression == 0 || (!classic && (name != "anger" || !os.IsNotExist(err))) {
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
	musicLEDs := ringLEDs{marker: filepath.Join(assets, ".ring-leds-detached")}
	if err := musicLEDs.restore(); err != nil {
		log.Printf("restore ring triggers: %v", err)
	}
	defer func() {
		if err := musicLEDs.restore(); err != nil {
			log.Printf("restore ring triggers: %v", err)
		}
	}()
	var voice voiceLevels
	conn, err := net.ListenUnixgram("unixgram", &net.UnixAddr{Name: socket, Net: "unixgram"})
	if err != nil {
		log.Printf("voice level unavailable: %v", err)
	} else {
		defer conn.Close()
		go voice.receive(conn)
	}
	var snapshot faceSnapshot
	snapshotListener, err := net.ListenUnix("unix", &net.UnixAddr{Name: faceSocket, Net: "unix"})
	if err != nil {
		log.Printf("face snapshot unavailable: %v", err)
	} else {
		defer snapshotListener.Close()
		go snapshot.serve(snapshotListener)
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
		snapshot.pixels.Store(nil)
		return screen.release()
	}
	defer screenTicker.Stop()

	var event dialogueEvent
	var started time.Time
	var wakeStarted time.Time
	var ringShown bool
	var music musicRing
	var volumeOverlay ringOverlay
	var musicActive bool
	var ringRetryAt time.Time
	var dancing bool
	var musicOwnsRing bool
	brightness := 100
	skin := classic
	dimmed := make([]byte, screenWidth*screenHeight*3)
	shifted := make([]byte, len(dimmed))
	var blankRow [screenWidth * 3]byte
	lastExpression := 0
	var closedMouthUntil time.Time
	presetFrame := func() []byte {
		now := time.Now()
		if elapsed := now.Sub(wakeStarted); elapsed < wakeIntro {
			if wake := skin.presets["wake"]; len(wake) > 0 {
				return screenAt(wake, elapsed)
			}
		}
		if event.Phase == "speaking" || now.Before(closedMouthUntil) {
			expression := voice.face(now)
			if expression != lastExpression {
				log.Printf("screen expression %s", []string{"neutral", "joy", "surprise", "empathy", "anger"}[expression])
				lastExpression = expression
			}
			mouth := 0
			if event.Phase == "speaking" {
				mouth = voice.mouth(now)
			}
			return skin.faces[expression][mouth]
		}
		elapsed := now.Sub(started)
		return screenAt(skin.presets[event.Phase], elapsed)
	}
	currentFrame := func() []byte {
		frame := presetFrame()
		if dancing && time.Since(wakeStarted) >= wakeIntro {
			if dx, dy := music.offset(time.Now()); dx != 0 {
				// Aura reaches the top row, so it only sways sideways.
				if !bytes.Equal(frame[:screenWidth*3], blankRow[:]) {
					dy = 0
				}
				clear(shifted)
				offset := (dy*screenWidth + dx) * 3
				copy(shifted[max(0, offset):], frame[max(0, -offset):])
				frame = shifted
			}
		}
		if brightness == 100 || len(frame) != len(dimmed) {
			return frame
		}
		for i, pixel := range frame {
			dimmed[i] = byte(int(pixel) * brightness / 100)
		}
		return dimmed
	}
	drawScreen := func() error {
		frame := currentFrame()
		if event.Phase == "speaking" || time.Now().Before(closedMouthUntil) || dancing || musicOwnsRing {
			snapshot.update(frame)
		} else {
			snapshot.pixels.Store(nil)
		}
		return screen.draw(frame)
	}
	for {
		select {
		case <-stop:
			return nil
		case <-screenTick:
			if err := drawScreen(); err != nil {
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
				if next.Phase == "idle" || next.Phase == "speaking" {
					wakeStarted = time.Time{}
				} else if (next.Phase == "listening" || next.Phase == "thinking") && (event.Phase == "" || event.Phase == "idle" ||
					next.Source == "алиса" || next.Source == "яндекс" || next.Source == "слово") && next.Source != "after_reply" {
					wakeStarted = now
				}
				if event.Phase == "speaking" && (next.Phase == "thinking" ||
					(next.Phase == "listening" && next.Source == "after_reply")) {
					closedMouthUntil = now.Add(1400 * time.Millisecond)
				} else {
					closedMouthUntil = time.Time{}
				}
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
			dialogueActive := event.Timestamp <= now.UnixMilli() && elapsed < event.lifetime()
			sample := voice.music.Load()
			sampleAge := now.UnixMilli() - (sample >> 16)
			wasMusic := musicActive
			musicActive = sampleAge >= 0 && sampleAge < 240
			dancing = musicActive && state.Lighting.MusicDance
			if musicActive {
				music.observe(now, sample, state.Lighting.MusicFlash)
			} else if wasMusic {
				music = musicRing{}
				volumeOverlay = ringOverlay{}
			}
			speaking := dialogueActive && event.Phase == "speaking" && voice.mouth(now) > 0
			musicRingEnabled := musicActive && state.Lighting.MusicRing
			musicOwnsRing = musicRingEnabled && !(speaking && state.Lighting.Ring)
			if !musicRingEnabled && musicLEDs.active {
				if err := musicLEDs.restore(); err != nil {
					log.Printf("restore ring triggers: %v", err)
				}
			}
			snapshot.music.Store(musicRingEnabled && !musicLEDs.active)
			if !dialogueActive && !musicOwnsRing {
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
				musicOwnsRing = false
				if musicLEDs.active {
					if err := musicLEDs.restore(); err != nil {
						log.Printf("restore muted ring triggers: %v", err)
					}
				}
				if err := ring.release(); err != nil {
					return err
				}
				if err := stopScreen(); err != nil {
					return err
				}
				ring.yielded = true
				continue
			}
			if musicRingEnabled && !musicLEDs.active && !now.Before(ringRetryAt) {
				if err := musicLEDs.open(); err != nil {
					log.Printf("independent ring unavailable: %v", err)
					ringRetryAt = now.Add(15 * time.Second)
				} else {
					ring.active = false
					volumeOverlay = ringOverlay{}
					snapshot.music.Store(false)
				}
			}
			ringPhase := event.Phase
			color := animation(event.Phase, elapsed)
			if musicOwnsRing {
				ringPhase = "music"
				lighting := state.Lighting
				color = music.draw(now, lighting.MusicPattern, lighting.MusicColor, lighting.MusicBrightness, lighting.MusicFlash)
			}
			var drawn bool
			if musicLEDs.active {
				if err := musicLEDs.draw(color); err != nil {
					log.Printf("write independent ring: %v", err)
					if restoreErr := musicLEDs.restore(); restoreErr != nil {
						log.Printf("restore ring triggers: %v", restoreErr)
					}
					ringRetryAt = now.Add(15 * time.Second)
					snapshot.music.Store(true)
				} else {
					drawn = true
				}
			} else if snapshot.music.Load() && volumeOverlay.showing(ring, now) {
				ringShown = false
			} else if musicOwnsRing {
				err = ring.drawMusic(color)
				drawn = err == nil
			} else if state.Lighting.Ring {
				if speaking && snapshot.music.Load() {
					err = ring.drawMusic(color)
					drawn = err == nil
				} else {
					drawn, err = ring.drawRing(color[:])
				}
			} else {
				err = ring.release()
				ringShown = false
			}
			if err != nil {
				return err
			}
			if drawn && !ringShown {
				log.Printf("ring phase %s", ringPhase)
				ringShown = true
			}
			animated := event.Phase == "speaking" || now.Before(closedMouthUntil) || dancing || musicOwnsRing
			if !dialogueActive || !state.Lighting.Screen ||
				(lease != "" && !animated && elapsed < 300*time.Millisecond && screenTick == nil) ||
				nativeShowing(lease, now, animated) {
				if err := stopScreen(); err != nil {
					return err
				}
				continue
			}
			if changed || screenTick == nil {
				if err := drawScreen(); err != nil {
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
