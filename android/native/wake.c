#include <jni.h>
#include <stdint.h>
extern void *vosk_model_new(const char *);
extern void vosk_model_free(void *);
extern void *vosk_recognizer_new(void *, float);
extern void vosk_recognizer_free(void *);
extern int vosk_recognizer_accept_waveform(void *, const char *, int);
extern const char *vosk_recognizer_result(void *);
extern const char *vosk_recognizer_partial_result(void *);
extern void vosk_recognizer_reset(void *);
JNIEXPORT jlong JNICALL Java_local_yajarvis_Wake_open(JNIEnv *e, jclass c, jstring path) {
    const char *p = (*e)->GetStringUTFChars(e, path, 0);
    void *m = vosk_model_new(p);
    (*e)->ReleaseStringUTFChars(e, path, p);
    if (!m)
        return 0;
    void *r = vosk_recognizer_new(m, 16000);
    vosk_model_free(m);
    return (jlong)(intptr_t)r;
}
JNIEXPORT jstring JNICALL Java_local_yajarvis_Wake_feed(JNIEnv *e, jclass c, jlong handle, jbyteArray pcm) {
    void *r = (void *)(intptr_t)handle;
    if (!pcm) {
        vosk_recognizer_reset(r);
        return NULL;
    }
    jbyte *data = (*e)->GetByteArrayElements(e, pcm, 0);
    int done = vosk_recognizer_accept_waveform(r, (char *)data, (*e)->GetArrayLength(e, pcm));
    (*e)->ReleaseByteArrayElements(e, pcm, data, JNI_ABORT);
    return (*e)->NewStringUTF(e, done ? vosk_recognizer_result(r) : vosk_recognizer_partial_result(r));
}
JNIEXPORT void JNICALL Java_local_yajarvis_Wake_release(JNIEnv *e, jclass c, jlong handle) {
    vosk_recognizer_free((void *)(intptr_t)handle);
}
