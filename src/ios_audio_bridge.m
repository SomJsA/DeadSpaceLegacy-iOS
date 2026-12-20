/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
// Guest AudioSession calls use emulated state. Only the real app can activate
// the process audio session used by the OpenAL Soft RemoteIO output unit.
#import <AVFoundation/AVFoundation.h>
#import <UIKit/UIKit.h>
#include <stdio.h>

// SDL runs the guest on the main thread. Observe on the same queue and only
// while a game is running. Never request a microphone or force a route.
static id becameActive, interruption, route;
static BOOL interrupted;
static unsigned observations;
static NSString *oldCategory, *oldMode;
static AVAudioSessionCategoryOptions oldOptions;

static void reportSession(const char *event) {
    if (observations++ >= 40) return;
    AVAudioSession *s = AVAudioSession.sharedInstance;
    NSArray<AVAudioSessionPortDescription *> *ports = s.currentRoute.outputs;
    fprintf(stderr, "[DSaudio] event=%s category=%s mode=%s options=%lu outputs=%lu port=%s hz=%.0f channels=%ld volume=%.2f\n",
            event, s.category.UTF8String ?: "-", s.mode.UTF8String ?: "-",
            (unsigned long)s.categoryOptions, (unsigned long)ports.count,
            ports.firstObject.portType.UTF8String ?: "none", s.sampleRate,
            (long)s.outputNumberOfChannels, s.outputVolume);
}

static BOOL gameCategory(AVAudioSession *s) {
    return [s.category isEqualToString:AVAudioSessionCategoryPlayback]
        && [s.mode isEqualToString:AVAudioSessionModeDefault]
        && s.categoryOptions == AVAudioSessionCategoryOptionMixWithOthers;
}

static void enablePlayback(const char *event) {
    AVAudioSession *s = AVAudioSession.sharedInstance;
    NSError *categoryError = nil, *activeError = nil;
    BOOL configured = gameCategory(s) ||
        [s setCategory:AVAudioSessionCategoryPlayback mode:AVAudioSessionModeDefault
               options:AVAudioSessionCategoryOptionMixWithOthers error:&categoryError];
    BOOL active = [s setActive:YES error:&activeError];
    if (observations < 40) {
        fprintf(stderr, "[DSaudio] event=%s configured=%d category_error=%s/%ld activated=%d active_error=%s/%ld\n",
                event, (int)configured, categoryError.domain.UTF8String ?: "-", (long)categoryError.code,
                (int)active, activeError.domain.UTF8String ?: "-", (long)activeError.code);
    }
    reportSession("playback");
}

void touchhle_ios_audio_begin(void) {
    if (becameActive) return;
    AVAudioSession *s = AVAudioSession.sharedInstance;
    oldCategory = [s.category copy];
    oldMode = [s.mode copy];
    oldOptions = s.categoryOptions;
    observations = 0;
    interrupted = NO;
    reportSession("inherited");
    NSNotificationCenter *nc = NSNotificationCenter.defaultCenter;
    NSOperationQueue *queue = NSOperationQueue.mainQueue;
    interruption = [nc addObserverForName:AVAudioSessionInterruptionNotification object:s queue:queue
        usingBlock:^(NSNotification *note) {
            if (!interruption) return;
            NSUInteger type = [note.userInfo[AVAudioSessionInterruptionTypeKey] unsignedIntegerValue];
            if (type == AVAudioSessionInterruptionTypeBegan) {
                // Suspension is delivered on wake and need not have an end notification.
                interrupted = ![note.userInfo[AVAudioSessionInterruptionWasSuspendedKey] boolValue];
                reportSession("interruption-began");
                return;
            }
            NSUInteger options = [note.userInfo[AVAudioSessionInterruptionOptionKey] unsignedIntegerValue];
            interrupted = !(options & AVAudioSessionInterruptionOptionShouldResume);
            if (!interrupted && UIApplication.sharedApplication.applicationState == UIApplicationStateActive)
                enablePlayback("interruption-end");
            else
                reportSession("resume-deferred");
        }];
    becameActive = [nc addObserverForName:UIApplicationDidBecomeActiveNotification object:nil queue:queue
        usingBlock:^(NSNotification *note) {
            if (becameActive && !interrupted) enablePlayback("foreground");
        }];
    route = [nc addObserverForName:AVAudioSessionRouteChangeNotification object:s queue:queue
        usingBlock:^(NSNotification *note) {
            if (route) reportSession("route-change");
        }];
    enablePlayback("guest-start");
}

void touchhle_ios_audio_end(void) {
    if (!becameActive) return;
    NSNotificationCenter *nc = NSNotificationCenter.defaultCenter;
    [nc removeObserver:becameActive];
    [nc removeObserver:interruption];
    [nc removeObserver:route];
    becameActive = interruption = route = nil;
    AVAudioSession *s = AVAudioSession.sharedInstance;
    // Do not deactivate a shared container session or overwrite a later owner.
    if (oldCategory && oldMode && gameCategory(s))
        [s setCategory:oldCategory mode:oldMode options:oldOptions error:NULL];
#if !__has_feature(objc_arc)
    [oldCategory release];
    [oldMode release];
#endif
    oldCategory = oldMode = nil;
}
