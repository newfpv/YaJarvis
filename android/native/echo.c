#include <jni.h>
#include <stdint.h>
extern void *echo_new(void);
extern void echo_process(void *, int16_t *, const int16_t *);
extern void echo_free(void *);

JNIEXPORT jlong JNICALL Java_local_yajarvis_MusicEcho_create(JNIEnv *env, jclass cls) {
    return (jlong)(intptr_t)echo_new();
}
JNIEXPORT void JNICALL Java_local_yajarvis_MusicEcho_filter(JNIEnv *env, jclass cls, jlong h, jbyteArray mic,
                                                            jshortArray ref) {
    int16_t m[160], r[160];
    if (!h || (*env)->GetArrayLength(env, mic) != sizeof(m) ||
        (ref && (*env)->GetArrayLength(env, ref) != 160))
        return;
    (*env)->GetByteArrayRegion(env, mic, 0, sizeof(m), (jbyte *)m);
    if (ref)
        (*env)->GetShortArrayRegion(env, ref, 0, 160, r);
    echo_process((void *)(intptr_t)h, m, ref ? r : NULL);
    (*env)->SetByteArrayRegion(env, mic, 0, sizeof(m), (jbyte *)m);
}
JNIEXPORT void JNICALL Java_local_yajarvis_MusicEcho_destroy(JNIEnv *env, jclass cls, jlong h) {
    if (h)
        echo_free((void *)(intptr_t)h);
}
