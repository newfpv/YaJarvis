use jarvis_dsp::echo::{FRAME_SAMPLES, VoiceProcessor};

struct Echo {
    dsp: VoiceProcessor,
    out: Vec<i16>,
}

#[no_mangle]
extern "C" fn echo_new() -> *mut Echo {
    Box::into_raw(Box::new(Echo {
        dsp: VoiceProcessor::for_music(),
        out: Vec::with_capacity(FRAME_SAMPLES),
    }))
}

// The capture thread owns the handle. JNI provides one aligned 10 ms frame.
#[no_mangle]
unsafe extern "C" fn echo_process(
    handle: *mut Echo,
    mic: *mut [i16; FRAME_SAMPLES],
    reference: *const [i16; FRAME_SAMPLES],
) {
    let echo = &mut *handle;
    let input = &mut *mic;
    if let Some(frame) = reference.as_ref() {
        echo.dsp.feed_render(frame);
    }
    echo.dsp
        .process_capture(input, &mut echo.out, !reference.is_null());
    input.copy_from_slice(&echo.out);
}

#[no_mangle]
unsafe extern "C" fn echo_free(handle: *mut Echo) {
    drop(Box::from_raw(handle));
}
