/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
#import <UIKit/UIKit.h>
#import <objc/runtime.h>
#include "SDL.h"
#include <math.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

extern UIWindow *touchhle_ios_window(SDL_Window *window);

@interface TouchHLETextCard : UIView
@property(nonatomic, retain) UILabel *heading;
@property(nonatomic, retain) UILabel *body;
@property(nonatomic, retain) NSDictionary *style;
- (void)placeInViewport:(CGRect)viewport scale:(CGFloat)scale;
@end

@interface TouchHLEGameText : UIView
@property(nonatomic, retain) TouchHLETextCard *subtitle;
@property(nonatomic, retain) TouchHLETextCard *chapter;
@property(nonatomic, retain) TouchHLETextCard *objective;
@property(nonatomic) CGFloat aspect;
@property(nonatomic) CGFloat referenceHeight;
@property(nonatomic) BOOL stretch;
@property(nonatomic) uint64_t revision;
@end

@implementation TouchHLEGameText
- (void)dealloc {
    [_subtitle release];
    [_chapter release];
    [_objective release];
    [super dealloc];
}

- (void)layoutSubviews {
    [super layoutSubviews];
    CGRect viewport = self.bounds;
    if (CGRectIsEmpty(viewport)) return;
    if (!self.stretch) {
        CGFloat aspect = viewport.size.width >= viewport.size.height ? self.aspect : 1 / self.aspect;
        CGFloat width = MIN(viewport.size.width, viewport.size.height * aspect);
        CGFloat height = width / aspect;
        viewport = CGRectMake(CGRectGetMidX(viewport) - width / 2,
                              CGRectGetMidY(viewport) - height / 2, width, height);
    }
    CGFloat scale = viewport.size.height / self.referenceHeight;
    for (TouchHLETextCard *card in @[self.subtitle, self.objective, self.chapter]) {
        if (!card.hidden) [card placeInViewport:viewport scale:scale];
    }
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

static UIColor *cardColor(NSString *hex, CGFloat alpha) {
    unsigned int rgb = 0;
    [[NSScanner scannerWithString:[hex substringFromIndex:1]] scanHexInt:&rgb];
    return [UIColor colorWithRed:((rgb >> 16) & 255) / 255.0
                           green:((rgb >> 8) & 255) / 255.0
                            blue:(rgb & 255) / 255.0 alpha:alpha];
}

@implementation TouchHLETextCard
- (void)dealloc {
    [_heading release];
    [_body release];
    [_style release];
    [super dealloc];
}

- (void)placeInViewport:(CGRect)viewport scale:(CGFloat)scale {
    NSDictionary *style = self.style;
    CGFloat width = viewport.size.width * [style[@"width"] doubleValue] / 100;
    CGFloat maxHeight = viewport.size.height * [style[@"maxHeight"] doubleValue] / 100;
    CGFloat padding = [style[@"padding"] doubleValue] * scale;
    CGFloat textWidth = MAX(1, width - 2 * padding);
    BOOL hasHeading = self.heading.text.length != 0;
    BOOL isObjective = style[@"label"] != nil;
    BOOL bottom = [style[@"anchor"] isEqualToString:@"bottom-center"];
    NSNumber *headingSize = isObjective ? style[@"labelFontSize"] : style[@"secondaryFontSize"];
    CGFloat headingHeight = 0;
    CGFloat gap = 0;
    if (hasHeading) {
        self.heading.font = [UIFont systemFontOfSize:MAX(1, headingSize.doubleValue * scale)
                                              weight:UIFontWeightSemibold];
        headingHeight = ceil(self.heading.font.lineHeight);
        gap = [(isObjective ? style[@"labelGap"] : style[@"gap"]) doubleValue] * scale;
        self.heading.frame = CGRectMake(padding, padding, textWidth, headingHeight);
    }
    self.heading.hidden = !hasHeading;
    CGFloat bodyTop = padding + headingHeight + gap;
    CGFloat maxBodyHeight = MAX(1, maxHeight - bodyTop - padding);
    CGFloat fontSize = MAX(1, [style[@"fontSize"] doubleValue] * scale);
    self.body.font = [UIFont systemFontOfSize:fontSize weight:UIFontWeightSemibold];
    CGFloat bodyHeight = ceil([self.body sizeThatFits:CGSizeMake(textWidth, CGFLOAT_MAX)].height);
    while (bodyHeight > maxBodyHeight && self.body.font.pointSize > MAX(1, fontSize * 0.7)) {
        self.body.font = [self.body.font fontWithSize:MAX(1, self.body.font.pointSize - 1)];
        bodyHeight = ceil([self.body sizeThatFits:CGSizeMake(textWidth, CGFLOAT_MAX)].height);
    }
    bodyHeight = MIN(maxBodyHeight, bodyHeight);
    CGFloat height = bodyTop + bodyHeight + padding;
    self.body.frame = CGRectMake(padding, bodyTop, textWidth, bodyHeight);
    CGFloat x = CGRectGetMinX(viewport) + viewport.size.width * [style[@"x"] doubleValue] / 100 - width / 2;
    CGFloat y = CGRectGetMinY(viewport) + viewport.size.height * [style[@"y"] doubleValue] / 100
        - (bottom ? height : height / 2);
    self.frame = CGRectMake(MAX(CGRectGetMinX(viewport), MIN(x, CGRectGetMaxX(viewport) - width)),
                            MAX(CGRectGetMinY(viewport), MIN(y, CGRectGetMaxY(viewport) - height)),
                            width, height);
    self.layer.cornerRadius = [style[@"radius"] doubleValue] * scale;
    self.layer.borderWidth = [style[@"projectionBackground"] boolValue] ? 0.5 * scale : 0;
}
@end

static TouchHLETextCard *makeCard(NSDictionary *style) {
    TouchHLETextCard *card = [[[TouchHLETextCard alloc] initWithFrame:CGRectZero] autorelease];
    card.style = style;
    card.hidden = YES;
    card.clipsToBounds = YES;
    BOOL projection = [style[@"projectionBackground"] boolValue];
    card.backgroundColor = cardColor(style[@"background"], projection ? 0.38 : [style[@"opacity"] doubleValue]);
    card.layer.borderColor = cardColor(style[@"stroke"], projection ? 0.45 : 0).CGColor;
    UIFont *font = [UIFont systemFontOfSize:12 weight:UIFontWeightSemibold];
    card.heading = textLabel(font, NSTextAlignmentCenter, 1);
    card.heading.textColor = cardColor(style[@"labelColor"] ?: style[@"secondaryColor"] ?: style[@"color"], 1);
    card.body = textLabel(font, NSTextAlignmentCenter, 3);
    card.body.textColor = cardColor(style[@"color"], 1);
    card.body.hidden = NO;
    [card addSubview:card.heading];
    [card addSubview:card.body];
    return card;
}

static TouchHLEGameText *makeTextView(const char *styleJSON, BOOL stretch) {
    NSData *data = [NSData dataWithBytes:styleJSON length:strlen(styleJSON)];
    NSDictionary *root = [NSJSONSerialization JSONObjectWithData:data options:0 error:NULL];
    NSDictionary *layers = root[@"layers"];
    NSDictionary *reference = root[@"reference"];
    if (!layers[@"subtitle"] || !layers[@"chapter"] || !layers[@"objective"]
        || [reference[@"aspect"] doubleValue] <= 0 || [reference[@"height"] doubleValue] <= 0) return nil;
    TouchHLEGameText *view = [[[TouchHLEGameText alloc] initWithFrame:CGRectZero] autorelease];
    view.translatesAutoresizingMaskIntoConstraints = NO;
    view.userInteractionEnabled = NO;
    view.accessibilityElementsHidden = YES;
    view.revision = UINT64_MAX;
    view.aspect = [reference[@"aspect"] doubleValue];
    view.referenceHeight = [reference[@"height"] doubleValue];
    view.stretch = stretch;
    view.subtitle = makeCard(layers[@"subtitle"]);
    view.chapter = makeCard(layers[@"chapter"]);
    view.objective = makeCard(layers[@"objective"]);
    for (TouchHLETextCard *card in @[view.subtitle, view.objective, view.chapter])
        [view addSubview:card];
    return view;
}

static void setCardText(TouchHLETextCard *card, NSString *heading, const char *value) {
    NSString *text = value ? [NSString stringWithUTF8String:value] : nil;
    card.heading.text = heading;
    card.body.text = text;
    card.hidden = text.length == 0;
}

bool touchhle_ios_text_present(SDL_Window *window, const char *subtitle,
                              const char *chapter, const char *objective, const char *styleJSON,
                              bool stretch, uint64_t revision) {
    if (![NSThread isMainThread]) return false;
    UIWindow *host = touchhle_ios_window(window);
    UIView *drawable = host.rootViewController.view;
    if (!drawable || drawable.window != host || CGRectIsEmpty(drawable.bounds)) return false;
    TouchHLEGameText *view = objc_getAssociatedObject(host, &gameTextKey);
    BOOL needsAttach = !view || view.superview != drawable;
    if (!needsAttach && view.revision == revision) return true;

    @autoreleasepool {
        if (!view) {
            view = makeTextView(styleJSON, stretch);
            if (!view) return false;
            objc_setAssociatedObject(host, &gameTextKey, view, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
        }
        if (needsAttach) {
            [view removeFromSuperview];
            [drawable addSubview:view];
            [NSLayoutConstraint activateConstraints:@[
                [view.leadingAnchor constraintEqualToAnchor:drawable.leadingAnchor],
                [view.trailingAnchor constraintEqualToAnchor:drawable.trailingAnchor],
                [view.topAnchor constraintEqualToAnchor:drawable.topAnchor],
                [view.bottomAnchor constraintEqualToAnchor:drawable.bottomAnchor],
            ]];
        }
        setCardText(view.subtitle, nil, subtitle);
        const char *title = chapter ? strchr(chapter, '\n') : NULL;
        NSString *number = title ? [[[NSString alloc] initWithBytes:chapter
            length:(NSUInteger)(title - chapter) encoding:NSUTF8StringEncoding] autorelease] : nil;
        setCardText(view.chapter, number, title ? title + 1 : chapter);
        NSString *objectiveLabel = touchhle_ios_text_is_chinese() ? view.objective.style[@"label"] : @"Objective:";
        setCardText(view.objective, objectiveLabel, objective);
        [view setNeedsLayout];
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
