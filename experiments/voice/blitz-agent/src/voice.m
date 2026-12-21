#import <AVFAudio/AVFAudio.h>
#import <Foundation/Foundation.h>

// The two blocks retain the callbacks until the last engine render has finished.
extern void blitz_drop(void *);
extern void blitz_input(void *, const float *, uint32_t, uint32_t, uint32_t);
extern void blitz_output(void *, float *, uint32_t);

@interface BlitzCallbacks : NSObject {
@public void *context;
}
@end
@implementation BlitzCallbacks
- (void)dealloc { blitz_drop(context); }
@end

static BOOL connectNodes(AVAudioEngine *engine, AVAudioNode *a, AVAudioNode *b, AVAudioFormat *format) {
#if __MAC_OS_X_VERSION_MAX_ALLOWED >= 270000
    if (@available(macOS 27.0, *)) {
        if ([engine respondsToSelector:@selector(connect:to:format:error:)]) {
            return [engine connect:a to:b format:format error:NULL];
        }
    }
#endif
    // SDK 27 marks the only connection API available on macOS 26 as deprecated.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    [engine connect:a to:b format:format];
#pragma clang diagnostic pop
    return YES;
}

// Takes ownership of context on success and failure. No unprocessed fallback.
void *blitz_open(void *context) {
    @autoreleasepool {
        BlitzCallbacks *callbacks = [BlitzCallbacks new];
        callbacks->context = context;
        AVAudioEngine *engine = [AVAudioEngine new];
        @try {
            NSError *error = nil;
            AVAudioInputNode *input = engine.inputNode;
            if (![input setVoiceProcessingEnabled:YES error:&error]) {
                NSLog(@"Blitz voice processing: %@", error);
                return NULL;
            }
            if (@available(macOS 14.0, *)) {
                input.voiceProcessingOtherAudioDuckingConfiguration =
                    (AVAudioVoiceProcessingOtherAudioDuckingConfiguration){NO, AVAudioVoiceProcessingOtherAudioDuckingLevelMin};
            }
            // VoiceProcessingIO requires identical client formats on both buses.
            AVAudioFormat *mic = [[AVAudioFormat alloc] initStandardFormatWithSampleRate:24000 channels:1];
            if (!mic.channelCount || mic.sampleRate < 16000 ||
                mic.commonFormat != AVAudioPCMFormatFloat32) return NULL;
            const uint32_t hz = (uint32_t)mic.sampleRate;
            AVAudioSinkNode *sink = [[AVAudioSinkNode alloc] initWithReceiverBlock:
                ^OSStatus(const AudioTimeStamp *time __attribute__((unused)), AVAudioFrameCount frames, const AudioBufferList *buffers) {
                    const AudioBuffer first = buffers->mBuffers[0];
                    if (first.mData && frames && first.mNumberChannels &&
                        first.mDataByteSize >= frames * first.mNumberChannels * sizeof(float)) {
                        blitz_input(callbacks->context, first.mData, frames, first.mNumberChannels, hz);
                    }
                    return noErr;
                }];
            [engine attachNode:sink];
            if (!connectNodes(engine, input, sink, mic)) return NULL;

            // Route Gemini audio through this same engine as the echo reference.
            AVAudioFormat *mono = mic;
            AVAudioSourceNode *source = [[AVAudioSourceNode alloc] initWithFormat:mono renderBlock:
                ^OSStatus(BOOL *silence, const AudioTimeStamp *time __attribute__((unused)), AVAudioFrameCount frames, AudioBufferList *buffers) {
                    AudioBuffer *out = &buffers->mBuffers[0];
                    if (!out->mData || out->mDataByteSize < frames * sizeof(float)) return -50;
                    blitz_output(callbacks->context, out->mData, frames);
                    *silence = NO;
                    return noErr;
                }];
            [engine attachNode:source];
            if (!connectNodes(engine, source, engine.outputNode, mono)) return NULL;
            [engine prepare];
            if (![engine startAndReturnError:&error]) {
                NSLog(@"Blitz audio engine: %@", error);
                return NULL;
            }
            if (!input.voiceProcessingEnabled || !engine.outputNode.voiceProcessingEnabled ||
                input.voiceProcessingBypassed) {
                [engine stop];
                return NULL;
            }
            return (__bridge_retained void *)engine;
        } @catch (NSException *exception) {
            [engine stop];
            NSLog(@"Blitz audio: %@", exception.reason);
            return NULL;
        }
    }
}

void blitz_close(void *ptr) {
    @autoreleasepool {
        AVAudioEngine *engine = (__bridge_transfer AVAudioEngine *)ptr;
        [engine stop];
        [engine reset];
    }
}

void blitz_test_bypass(void *ptr, bool bypass) {
    AVAudioEngine *engine = (__bridge AVAudioEngine *)ptr;
    engine.inputNode.voiceProcessingBypassed = bypass;
}
