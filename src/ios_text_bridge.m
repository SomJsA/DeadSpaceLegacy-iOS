/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
#import <UIKit/UIKit.h>
#import <objc/runtime.h>
#include "SDL.h"
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>

extern UIWindow *touchhle_ios_window(SDL_Window *window);

@interface TouchHLEGameText : UIView
@property(nonatomic, retain) UILabel *subtitle;
@property(nonatomic, retain) UILabel *chapter;
@property(nonatomic, retain) UILabel *objective;
@property(nonatomic) uint64_t revision;
@end

@implementation TouchHLEGameText
- (void)dealloc {
    [_subtitle release];
    [_chapter release];
    [_objective release];
    [super dealloc];
}
@end

static char gameTextKey;

uint32_t touchhle_ios_text_preferences(void) {
    return (uint32_t)[[NSUserDefaults standardUserDefaults] integerForKey:@"DSHostTextLayers"];
}

bool touchhle_ios_text_is_chinese(void) {
    return [[NSLocale preferredLanguages].firstObject hasPrefix:@"zh"];
}

static UILabel *textLabel(UIFont *font, NSTextAlignment alignment, NSInteger lines) {
    UILabel *label = [[[UILabel alloc] initWithFrame:CGRectZero] autorelease];
    label.translatesAutoresizingMaskIntoConstraints = NO;
    label.font = font;
    label.textColor = UIColor.whiteColor;
    label.shadowColor = UIColor.blackColor;
    label.shadowOffset = CGSizeMake(1.0, 1.0);
    label.textAlignment = alignment;
    label.numberOfLines = lines;
    label.lineBreakMode = NSLineBreakByTruncatingTail;
    label.adjustsFontSizeToFitWidth = YES;
    label.minimumScaleFactor = 0.65;
    label.isAccessibilityElement = NO;
    label.hidden = YES;
    return label;
}

static TouchHLEGameText *makeTextView(void) {
    TouchHLEGameText *view = [[[TouchHLEGameText alloc] initWithFrame:CGRectZero] autorelease];
    view.translatesAutoresizingMaskIntoConstraints = NO;
    view.userInteractionEnabled = NO;
    view.accessibilityElementsHidden = YES;
    view.revision = UINT64_MAX;
    view.subtitle = textLabel([UIFont systemFontOfSize:17 weight:UIFontWeightSemibold],
        NSTextAlignmentCenter, 3);
    view.chapter = textLabel([UIFont systemFontOfSize:24 weight:UIFontWeightSemibold],
        NSTextAlignmentCenter, 3);
    view.objective = textLabel([UIFont systemFontOfSize:16 weight:UIFontWeightSemibold],
        NSTextAlignmentRight, 3);
    view.objective.textColor = [UIColor colorWithRed:0.65 green:0.91 blue:0.99 alpha:1.0];
    for (UILabel *label in @[view.subtitle, view.chapter, view.objective]) {
        [view addSubview:label];
    }
    [NSLayoutConstraint activateConstraints:@[
        [view.subtitle.leadingAnchor constraintEqualToAnchor:view.leadingAnchor constant:20],
        [view.subtitle.trailingAnchor constraintEqualToAnchor:view.trailingAnchor constant:-20],
        [view.subtitle.bottomAnchor constraintEqualToAnchor:view.bottomAnchor constant:-18],
        [view.chapter.leadingAnchor constraintEqualToAnchor:view.leadingAnchor constant:24],
        [view.chapter.trailingAnchor constraintEqualToAnchor:view.trailingAnchor constant:-24],
        [view.chapter.centerYAnchor constraintEqualToAnchor:view.centerYAnchor],
        [view.objective.trailingAnchor constraintEqualToAnchor:view.trailingAnchor constant:-18],
        [view.objective.widthAnchor constraintLessThanOrEqualToAnchor:view.widthAnchor multiplier:0.65],
        [view.objective.topAnchor constraintEqualToAnchor:view.topAnchor constant:16],
    ]];
    return view;
}

static void setText(UILabel *label, const char *value) {
    NSString *text = value ? [NSString stringWithUTF8String:value] : nil;
    label.text = text;
    label.hidden = text.length == 0;
}

bool touchhle_ios_text_present(SDL_Window *window, const char *subtitle,
                              const char *chapter, const char *objective, uint64_t revision) {
    if (![NSThread isMainThread]) return false;
    UIWindow *host = touchhle_ios_window(window);
    UIView *drawable = host.rootViewController.view;
    if (!drawable || !drawable.window || ![drawable.window isEqual:host]) return false;
    TouchHLEGameText *view = objc_getAssociatedObject(host, &gameTextKey);
    BOOL needsAttach = !view || view.superview != drawable;
    if (!needsAttach && view.revision == revision) return true;

    @autoreleasepool {
        if (!view) {
            view = makeTextView();
            objc_setAssociatedObject(host, &gameTextKey, view, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
        }
        if (needsAttach) {
            [view removeFromSuperview];
            [drawable addSubview:view];
            UILayoutGuide *safe = drawable.safeAreaLayoutGuide;
            [NSLayoutConstraint activateConstraints:@[
                [view.leadingAnchor constraintEqualToAnchor:safe.leadingAnchor],
                [view.trailingAnchor constraintEqualToAnchor:safe.trailingAnchor],
                [view.topAnchor constraintEqualToAnchor:safe.topAnchor],
                [view.bottomAnchor constraintEqualToAnchor:safe.bottomAnchor],
            ]];
        }
        setText(view.subtitle, subtitle);
        setText(view.chapter, chapter);
        setText(view.objective, objective);
        view.revision = revision;
    }
    return true;
}

extern int touchhle_ios_trial_color_size(SDL_Window *window, int *width, int *height);

static char trialLabelKey;
static char trialGeometryKey;

bool touchhle_ios_trial_hud_enabled(void) {
    id value = [[NSBundle mainBundle] objectForInfoDictionaryKey:@"DSHostTrialHUD"];
    return [value isKindOfClass:NSNumber.class] && [value boolValue];
}

static char trialDiagnosticsKey;

static NSString *trialPresentationPath(uint32_t path, bool chinese) {
    switch (path) {
        case 1: return chinese ? @"直渲" : @"Direct";
        case 2: return chinese ? @"GPU 复制" : @"GPU copy";
        case 3: return chinese ? @"CPU 读回" : @"CPU readback";
        default: return chinese ? @"待确认" : @"Unknown";
    }
}

static NSString *trialThermalState(NSProcessInfoThermalState state, bool chinese) {
    switch (state) {
        case NSProcessInfoThermalStateNominal: return chinese ? @"正常" : @"Nominal";
        case NSProcessInfoThermalStateFair: return chinese ? @"升温" : @"Fair";
        case NSProcessInfoThermalStateSerious: return chinese ? @"较热" : @"Serious";
        case NSProcessInfoThermalStateCritical: return chinese ? @"过热" : @"Critical";
        default: return chinese ? @"未知" : @"Unknown";
    }
}

bool touchhle_ios_trial_hud_present(SDL_Window *window, double fps, double p95, double p99,
                                  uint32_t presentationPath, uint32_t lastFrameAgeMs,
                                  uint32_t sourceWidth, uint32_t sourceHeight,
                                  uint32_t x, uint32_t y, uint32_t width, uint32_t height) {
    if (![NSThread isMainThread]) return false;
    UIWindow *host = touchhle_ios_window(window);
    UIView *drawable = host.rootViewController.view;
    if (!drawable || drawable.window != host) return false;

    @autoreleasepool {
        UILabel *label = objc_getAssociatedObject(host, &trialLabelKey);
        if (!label) {
            label = textLabel([UIFont monospacedDigitSystemFontOfSize:11 weight:UIFontWeightSemibold],
                              NSTextAlignmentLeft, 3);
            label.backgroundColor = [UIColor colorWithWhite:0 alpha:0.76];
            label.layer.cornerRadius = 5.0;
            label.clipsToBounds = YES;
            label.userInteractionEnabled = NO;
            label.accessibilityIdentifier = @"ds-trial-performance";
            objc_setAssociatedObject(host, &trialLabelKey, label, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
        }
        if (label.superview != drawable) {
            [label removeFromSuperview];
            [drawable addSubview:label];
            UILayoutGuide *safe = drawable.safeAreaLayoutGuide;
            [NSLayoutConstraint activateConstraints:@[
                [label.leadingAnchor constraintEqualToAnchor:safe.leadingAnchor constant:8],
                [label.topAnchor constraintEqualToAnchor:safe.topAnchor constant:6],
                [label.trailingAnchor constraintLessThanOrEqualToAnchor:safe.trailingAnchor constant:-8],
            ]];
            objc_setAssociatedObject(host, &trialGeometryKey, nil, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
        }

        int pointW = 0, pointH = 0, drawableW = 0, drawableH = 0;
        SDL_GetWindowSize(window, &pointW, &pointH);
        SDL_GL_GetDrawableSize(window, &drawableW, &drawableH);
        UIScreen *screen = host.screen;
        CGSize panel = screen.nativeBounds.size;
        NSString *geometry = [NSString stringWithFormat:
            @"comp=%ux%u sdl_points=%dx%d sdl_pixels=%dx%d viewport=%u,%u,%u,%u panel_native=%.0fx%.0f scale=%.2f view_scale=%.2f hidpi=%d",
            sourceWidth, sourceHeight, pointW, pointH, drawableW, drawableH, x, y, width, height,
            panel.width, panel.height, screen.nativeScale, drawable.contentScaleFactor,
            (SDL_GetWindowFlags(window) & SDL_WINDOW_ALLOW_HIGHDPI) != 0];
        if (![geometry isEqualToString:objc_getAssociatedObject(host, &trialGeometryKey)]) {
            int glW = 0, glH = 0;
            int status = touchhle_ios_trial_color_size(window, &glW, &glH);
            fprintf(stderr, "[IOSTrialOutput] %s color_rb=%dx%d query=%d\n",
                    geometry.UTF8String, glW, glH, status);
            if (status == 0)
                objc_setAssociatedObject(host, &trialGeometryKey, geometry, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
        }
        if ((width > height) != (sourceWidth > sourceHeight)) {
            uint32_t originalWidth = sourceWidth;
            sourceWidth = sourceHeight;
            sourceHeight = originalWidth;
        }
        NSString *metrics = p95 > 0.0
            ? [NSString stringWithFormat:@"FPS %.1f   P95 %.1f ms   P99 %.1f ms", fps, p95, p99]
            : [NSString stringWithFormat:@"FPS %.1f   P95 …   P99 …", fps];
        bool chinese = touchhle_ios_text_is_chinese();
        NSProcessInfo *info = NSProcessInfo.processInfo;
        NSProcessInfoThermalState thermal = info.thermalState;
        bool lowPower = info.isLowPowerModeEnabled;
        NSString *path = trialPresentationPath(presentationPath, chinese);
        NSString *heat = trialThermalState(thermal, chinese);
        NSString *power = lowPower ? (chinese ? @"  ·  低电量模式" : @"  ·  Low Power") : @"";
        NSString *stale = lastFrameAgeMs >= 1500
            ? [NSString stringWithFormat:(chinese ? @"  ·  %.1f 秒无新帧" : @"  ·  No new frame %.1fs"), lastFrameAgeMs / 1000.0]
            : @"";
        NSString *diagnostics = [NSString stringWithFormat:@"path=%u thermal=%ld low_power=%u",
                                 presentationPath, (long)thermal, (unsigned int)lowPower];
        if (![diagnostics isEqualToString:objc_getAssociatedObject(host, &trialDiagnosticsKey)]) {
            fprintf(stderr, "[IOSTrialHUD] %s\n", diagnostics.UTF8String);
            objc_setAssociatedObject(host, &trialDiagnosticsKey, diagnostics, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
        }
        label.text = [NSString stringWithFormat:@"  %@  \n  Render %u×%u  ·  View %u×%u  \n  %@ %@  ·  %@ %@%@%@  ",
                      metrics, sourceWidth, sourceHeight, width, height,
                      chinese ? @"呈现" : @"Path", path, chinese ? @"热态" : @"Thermal", heat, power, stale];
        label.hidden = NO;
    }
    return true;
}
