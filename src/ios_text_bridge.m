/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
#import <UIKit/UIKit.h>
#import <objc/runtime.h>
#include "SDL.h"
#include <math.h>
#include <stdbool.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

extern UIWindow *touchhle_ios_window(SDL_Window *window);

@interface TouchHLEWrappedText : UIView
@property(nonatomic, retain) NSTextStorage *storage;
@property(nonatomic, retain) NSLayoutManager *manager;
@property(nonatomic, retain) NSTextContainer *container;
- (CGFloat)fitText:(NSString *)text color:(UIColor *)color width:(CGFloat)width
            height:(CGFloat)height lines:(NSUInteger)maxLines from:(CGFloat)minimum
                to:(CGFloat)maximum lineHeight:(CGFloat)spacing;
@end

@implementation TouchHLEWrappedText
- (instancetype)initWithFrame:(CGRect)frame {
    if ((self = [super initWithFrame:frame])) {
        self.opaque = NO;
        self.backgroundColor = UIColor.clearColor;
        self.storage = [[[NSTextStorage alloc] init] autorelease];
        self.manager = [[[NSLayoutManager alloc] init] autorelease];
        self.container = [[[NSTextContainer alloc] initWithSize:CGSizeMake(1, 100000)] autorelease];
        self.container.lineFragmentPadding = 0;
        self.container.lineBreakMode = NSLineBreakByWordWrapping;
        [self.storage addLayoutManager:self.manager];
        [self.manager addTextContainer:self.container];
    }
    return self;
}

- (void)dealloc {
    [_storage release];
    [_manager release];
    [_container release];
    [super dealloc];
}

- (CGFloat)measure:(NSString *)text color:(UIColor *)color fontSize:(CGFloat)size
       lineHeight:(CGFloat)spacing lines:(NSUInteger *)lines {
    NSMutableParagraphStyle *paragraph = [[[NSMutableParagraphStyle alloc] init] autorelease];
    paragraph.alignment = NSTextAlignmentCenter;
    paragraph.lineBreakMode = NSLineBreakByWordWrapping;
    paragraph.lineHeightMultiple = spacing;
    UIFont *font = [UIFont systemFontOfSize:size weight:UIFontWeightSemibold];
    NSAttributedString *value = [[[NSAttributedString alloc] initWithString:text
        attributes:@{NSFontAttributeName:font, NSForegroundColorAttributeName:color,
                     NSParagraphStyleAttributeName:paragraph}] autorelease];
    [self.storage setAttributedString:value];
    NSRange glyphs = [self.manager glyphRangeForTextContainer:self.container];
    __block NSUInteger count = 0;
    [self.manager enumerateLineFragmentsForGlyphRange:glyphs
        usingBlock:^(CGRect rect, CGRect used, NSTextContainer *container, NSRange glyphRange, BOOL *stop) {
            (void)rect; (void)used; (void)container; (void)glyphRange; (void)stop;
            count++;
        }];
    *lines = count;
    return ceil(CGRectGetMaxY([self.manager usedRectForTextContainer:self.container]));
}

- (CGFloat)fitText:(NSString *)text color:(UIColor *)color width:(CGFloat)width
            height:(CGFloat)height lines:(NSUInteger)maxLines from:(CGFloat)minimum
                to:(CGFloat)maximum lineHeight:(CGFloat)spacing {
    self.hidden = text.length == 0;
    if (self.hidden) return 0;
    self.container.size = CGSizeMake(MAX(1, width), 100000);
    // Measure the same glyph layout that is drawn. Truncating the three-line
    // measurement would incorrectly report an overlong caption as fitting.
    NSUInteger lines = 0;
    CGFloat hi = MAX(minimum, maximum), lo = minimum;
    CGFloat used = [self measure:text color:color fontSize:hi lineHeight:spacing lines:&lines];
    if (lines > maxLines || used > height) {
        for (NSUInteger attempt = 0; attempt < 14; attempt++) {
            CGFloat size = (lo + hi) / 2;
            used = [self measure:text color:color fontSize:size lineHeight:spacing lines:&lines];
            if (lines <= maxLines && used <= height) lo = size;
            else hi = size;
        }
        used = [self measure:text color:color fontSize:lo lineHeight:spacing lines:&lines];
    }
    [self setNeedsDisplay];
    return ceil(used);
}

- (void)drawRect:(CGRect)dirtyRect {
    (void)dirtyRect;
    CGContextRef context = UIGraphicsGetCurrentContext();
    CGContextSaveGState(context);
    CGContextSetShadowWithColor(context, CGSizeMake(0, 1), 0.8, UIColor.blackColor.CGColor);
    [self.manager drawGlyphsForGlyphRange:[self.manager glyphRangeForTextContainer:self.container]
                                  atPoint:CGPointZero];
    CGContextRestoreGState(context);
}
@end

@interface TouchHLETextCard : UIView
@property(nonatomic, retain) TouchHLEWrappedText *heading;
@property(nonatomic, retain) TouchHLEWrappedText *body;
@property(nonatomic, retain) TouchHLEWrappedText *secondary;
@property(nonatomic, retain) NSDictionary *style;
@property(nonatomic, copy) NSString *headingText;
@property(nonatomic, copy) NSString *bodyText;
@property(nonatomic, copy) NSString *secondaryText;
@property(nonatomic) BOOL chapter;
- (void)placeInViewport:(CGRect)viewport scale:(CGFloat)scale;
@end

@interface TouchHLEGameText : UIView
@property(nonatomic, retain) TouchHLETextCard *subtitle;
@property(nonatomic, retain) TouchHLETextCard *chapter;
@property(nonatomic, retain) TouchHLETextCard *objective;
@property(nonatomic) CGFloat referenceHeight;
@property(nonatomic) CGRect normalizedViewport;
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
    CGRect v = self.normalizedViewport, b = self.bounds;
    if (CGRectIsEmpty(v) || CGRectIsEmpty(b)) return;
    CGRect viewport = CGRectMake(b.origin.x + v.origin.x * b.size.width,
                                 b.origin.y + v.origin.y * b.size.height,
                                 v.size.width * b.size.width, v.size.height * b.size.height);
    // The 3D background reaches the continuous physical edge, but host text
    // and other interactive overlays stay inside the system safe area. If the
    // intersection is empty (for example an unusual rotated coordinate space),
    // keep the original viewport rather than hiding the overlay.
    CGRect safeBounds = UIEdgeInsetsInsetRect(b, self.safeAreaInsets);
    CGRect safeViewport = CGRectIntersection(viewport, safeBounds);
    if (!CGRectIsEmpty(safeViewport)) viewport = safeViewport;
    CGFloat scale = viewport.size.height / self.referenceHeight;
    for (TouchHLETextCard *card in @[self.subtitle, self.objective, self.chapter]) {
        if (!card.hidden) [card placeInViewport:viewport scale:scale];
    }
}
@end

static char gameTextKey;

extern bool touchhle_ios_text_is_chinese(void);

static _Atomic(bool) landscapeFlipped;
static char rotationKey;

bool touchhle_ios_screen_flipped(void) {
    return atomic_load_explicit(&landscapeFlipped, memory_order_relaxed);
}

@interface TouchHLERotation : NSObject
@property(nonatomic, retain) UIButton *button;
@property(nonatomic) UIDeviceOrientation initialSide;
@property(nonatomic) UIDeviceOrientation observedSide;
@property(nonatomic) NSUInteger observation;
- (void)observe;
@end

@implementation TouchHLERotation
- (instancetype)init {
    if ((self = [super init])) {
        self.button = [UIButton buttonWithType:UIButtonTypeSystem];
        UIButtonConfiguration *style = [UIButtonConfiguration filledButtonConfiguration];
        style.title = @"↻";
        style.baseBackgroundColor = [UIColor colorWithWhite:0.08 alpha:0.86];
        style.baseForegroundColor = UIColor.whiteColor;
        self.button.configuration = style;
        self.button.translatesAutoresizingMaskIntoConstraints = NO;
        self.button.accessibilityIdentifier = @"game-confirm-rotation";
        self.button.accessibilityLabel = touchhle_ios_text_is_chinese() ? @"确认翻转横屏" : @"Confirm screen rotation";
        self.button.hidden = YES;
        [self.button addTarget:self action:@selector(confirm) forControlEvents:UIControlEventPrimaryActionTriggered];
        [UIDevice.currentDevice beginGeneratingDeviceOrientationNotifications];
        NSNotificationCenter *center = NSNotificationCenter.defaultCenter;
        [center addObserver:self selector:@selector(orientationChanged:)
                       name:UIDeviceOrientationDidChangeNotification object:nil];
        [center addObserver:self selector:@selector(resign:) name:UIApplicationWillResignActiveNotification object:nil];
    }
    return self;
}

- (void)dealloc {
    [NSNotificationCenter.defaultCenter removeObserver:self];
    [UIDevice.currentDevice endGeneratingDeviceOrientationNotifications];
    [_button release];
    [super dealloc];
}

- (void)orientationChanged:(NSNotification *)notification {
    (void)notification;
    [self observe];
}

- (void)resign:(NSNotification *)notification {
    (void)notification;
    self.observation++;
    self.observedSide = UIDeviceOrientationUnknown;
    self.button.hidden = YES;
}

- (void)observe {
    UIDeviceOrientation side = UIDevice.currentDevice.orientation;
    if (!UIDeviceOrientationIsLandscape(side) || UIApplication.sharedApplication.applicationState != UIApplicationStateActive) {
        if (self.observedSide != UIDeviceOrientationUnknown) [self resign:nil];
        return;
    }
    if (!UIDeviceOrientationIsLandscape(self.initialSide)) {
        // UIKit interface orientations reverse the device-side names. SDL
        // keeps that initial host side locked; the game and input flip together.
        UIWindow *window = self.button.window;
        UIInterfaceOrientation initial;
#if __IPHONE_OS_VERSION_MAX_ALLOWED >= 260000
        if (@available(iOS 26.0, *)) {
            initial = window.windowScene.effectiveGeometry.interfaceOrientation;
        } else
#endif
        {
            initial = window.windowScene.interfaceOrientation;
        }
        if (!UIInterfaceOrientationIsLandscape(initial)) {
            initial = UIApplication.sharedApplication.statusBarOrientation;
        }
        if (!UIInterfaceOrientationIsLandscape(initial)) return;
        self.initialSide = initial == UIInterfaceOrientationLandscapeLeft
            ? UIDeviceOrientationLandscapeRight : UIDeviceOrientationLandscapeLeft;
    }
    BOOL pending = (side != self.initialSide) != touchhle_ios_screen_flipped();
    if (!pending) {
        if (self.observedSide != UIDeviceOrientationUnknown) [self resign:nil];
        return;
    }
    if (self.observedSide == side) return;
    self.observedSide = side;
    NSUInteger observation = ++self.observation;
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 700 * NSEC_PER_MSEC), dispatch_get_main_queue(), ^{
        if (self.observation == observation && UIDevice.currentDevice.orientation == side
            && UIApplication.sharedApplication.applicationState == UIApplicationStateActive && self.button.window)
            self.button.hidden = NO;
    });
}

- (void)confirm {
    if (self.button.hidden || self.observedSide != UIDevice.currentDevice.orientation) return;
    atomic_store_explicit(&landscapeFlipped, self.observedSide != self.initialSide, memory_order_relaxed);
    [self resign:nil];
}
@end

void touchhle_ios_rotation_present(SDL_Window *window) {
    if (![NSThread isMainThread]) return;
    UIWindow *host = touchhle_ios_window(window);
    UIView *view = host.rootViewController.view;
    if (!view || view.window != host || view.bounds.size.width <= view.bounds.size.height) return;
    TouchHLERotation *rotation = objc_getAssociatedObject(host, &rotationKey);
    if (!rotation) {
        rotation = [[[TouchHLERotation alloc] init] autorelease];
        objc_setAssociatedObject(host, &rotationKey, rotation, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
    }
    UIButton *button = rotation.button;
    if (button.superview != view) {
        [button removeFromSuperview];
        [view addSubview:button];
        UILayoutGuide *safe = view.safeAreaLayoutGuide;
        [NSLayoutConstraint activateConstraints:@[
            [button.trailingAnchor constraintEqualToAnchor:safe.trailingAnchor constant:-10],
            [button.topAnchor constraintEqualToAnchor:safe.topAnchor constant:10],
            [button.widthAnchor constraintEqualToConstant:44],
            [button.heightAnchor constraintEqualToConstant:44],
        ]];
    }
    [rotation observe];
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
    [_secondary release];
    [_style release];
    [_headingText release];
    [_bodyText release];
    [_secondaryText release];
    [super dealloc];
}

- (void)placeInViewport:(CGRect)viewport scale:(CGFloat)scale {
    NSDictionary *style = self.style;
    CGFloat width = MIN(viewport.size.width - 4 * scale, viewport.size.width * [style[@"width"] doubleValue] / 100);
    CGFloat maxHeight = viewport.size.height * [style[@"maxHeight"] doubleValue] / 100;
    BOOL objective = style[@"label"] != nil;
    BOOL bilingual = self.secondaryText.length != 0;
    BOOL hasHeading = self.headingText.length != 0;
    CGFloat padding = self.chapter ? MAX(2 * scale, width * 0.018) : [style[@"padding"] doubleValue] * scale;
    CGFloat textWidth = MAX(1, width - 2 * padding);
    CGFloat gap = self.chapter ? maxHeight * 0.035 : [style[@"labelGap"] doubleValue] * scale;
    CGFloat labelHeight = self.chapter ? MAX(16 * scale, maxHeight * 0.189) : [style[@"labelFontSize"] doubleValue] * scale;
    CGFloat lineSpacing = [style[@"lineHeight"] doubleValue];
    CGFloat contentHeight = MAX(1, maxHeight - 2 * padding);
    CGFloat headingHeight = [self.heading fitText:self.headingText
        color:cardColor(style[@"labelColor"] ?: style[@"color"], 1)
        width:textWidth height:contentHeight lines:1 from:0.5 to:labelHeight lineHeight:1];
    CGFloat available = MAX(1, contentHeight - headingHeight - (hasHeading ? gap : 0) - (bilingual ? gap : 0));
    CGFloat maxBodyFont = self.chapter ? available * (bilingual ? 0.57 : 0.9)
        : [(objective ? style[@"maxFontSize"] : style[@"fontSize"]) doubleValue] * scale;
    CGFloat bodyHeight = [self.body fitText:self.bodyText color:cardColor(style[@"color"], 1)
        width:textWidth height:(bilingual ? available * 0.57 : available)
        lines:(self.chapter ? 1 : objective ? 2 : 3) from:0.5 to:maxBodyFont lineHeight:lineSpacing];
    CGFloat secondaryHeight = [self.secondary fitText:self.secondaryText
        color:cardColor(style[@"secondaryColor"] ?: style[@"color"], 1) width:textWidth
        height:MAX(1, available - bodyHeight) lines:1 from:0.5
        to:MAX(1, available * 0.43) lineHeight:1];
    CGFloat used = headingHeight + bodyHeight + secondaryHeight + (hasHeading ? gap : 0) + (bilingual ? gap : 0);
    CGFloat height = objective ? maxHeight : MIN(maxHeight, used + 2 * padding);
    CGFloat top = MAX(padding, (height - used) / 2);
    self.heading.frame = CGRectMake(padding, top, textWidth, headingHeight);
    if (hasHeading) top += headingHeight + gap;
    self.body.frame = CGRectMake(padding, top, textWidth, bodyHeight);
    self.secondary.frame = CGRectMake(padding, top + bodyHeight + gap, textWidth, secondaryHeight);
    CGFloat x = CGRectGetMinX(viewport) + viewport.size.width * [style[@"x"] doubleValue] / 100 - width / 2;
    CGFloat y = CGRectGetMinY(viewport) + viewport.size.height * [style[@"y"] doubleValue] / 100
        - ([style[@"anchor"] isEqualToString:@"bottom-center"] ? height : height / 2);
    self.frame = CGRectMake(MAX(CGRectGetMinX(viewport), MIN(x, CGRectGetMaxX(viewport) - width)),
                            MAX(CGRectGetMinY(viewport), MIN(y, CGRectGetMaxY(viewport) - height)),
                            width, height);
    self.layer.cornerRadius = [style[@"radius"] doubleValue] * scale;
    self.layer.borderWidth = [style[@"projectionBackground"] boolValue] ? 0.5 * scale : 0;
}
@end

static TouchHLETextCard *makeCard(NSDictionary *style, BOOL chapter) {
    TouchHLETextCard *card = [[[TouchHLETextCard alloc] initWithFrame:CGRectZero] autorelease];
    card.style = style;
    card.chapter = chapter;
    card.hidden = YES;
    card.clipsToBounds = YES;
    card.backgroundColor = cardColor(style[@"background"], [style[@"projectionBackground"] boolValue]
        ? 0.38 : [style[@"opacity"] doubleValue]);
    card.layer.borderColor = cardColor(style[@"stroke"], 0.45).CGColor;
    card.heading = [[[TouchHLEWrappedText alloc] initWithFrame:CGRectZero] autorelease];
    card.body = [[[TouchHLEWrappedText alloc] initWithFrame:CGRectZero] autorelease];
    card.secondary = [[[TouchHLEWrappedText alloc] initWithFrame:CGRectZero] autorelease];
    for (UIView *view in @[card.heading, card.body, card.secondary])
        [card addSubview:view];
    return card;
}

static TouchHLEGameText *makeTextView(const char *styleJSON) {
    NSData *data = [NSData dataWithBytes:styleJSON length:strlen(styleJSON)];
    NSDictionary *root = [NSJSONSerialization JSONObjectWithData:data options:0 error:NULL];
    NSDictionary *layers = root[@"layers"];
    NSDictionary *reference = root[@"reference"];
    if (!layers[@"subtitle"] || !layers[@"chapter"] || !layers[@"objective"]
        || [reference[@"height"] doubleValue] <= 0) return nil;
    TouchHLEGameText *view = [[[TouchHLEGameText alloc] initWithFrame:CGRectZero] autorelease];
    view.translatesAutoresizingMaskIntoConstraints = NO;
    view.userInteractionEnabled = NO;
    view.accessibilityElementsHidden = YES;
    view.revision = UINT64_MAX;
    view.referenceHeight = [reference[@"height"] doubleValue];
    view.subtitle = makeCard(layers[@"subtitle"], NO);
    view.chapter = makeCard(layers[@"chapter"], YES);
    view.objective = makeCard(layers[@"objective"], NO);
    for (TouchHLETextCard *card in @[view.subtitle, view.objective, view.chapter])
        [view addSubview:card];
    return view;
}

static void setCardText(TouchHLETextCard *card, const char *value, BOOL hasHeading) {
    NSString *text = value ? [NSString stringWithUTF8String:value] : nil;
    NSString *heading = nil, *secondary = nil;
    if (hasHeading && text) {
        NSRange split = [text rangeOfString:@"\n"];
        if (split.location != NSNotFound) {
            heading = [text substringToIndex:split.location];
            text = [text substringFromIndex:split.location + 1];
        }
    }
    if (card.chapter && text) {
        NSRange split = [text rangeOfString:@"\n"];
        if (split.location != NSNotFound) {
            secondary = [text substringFromIndex:split.location + 1];
            text = [text substringToIndex:split.location];
        }
    }
    card.headingText = heading;
    card.bodyText = text;
    card.secondaryText = secondary;
    card.hidden = text.length == 0;
}

bool touchhle_ios_text_present(SDL_Window *window, const char *subtitle,
                              const char *chapter, const char *objective, const char *styleJSON,
                              const uint32_t rect[4], uint32_t width, uint32_t height,
                              uint64_t revision) {
    if (![NSThread isMainThread]) return false;
    UIWindow *host = touchhle_ios_window(window);
    UIView *drawable = host.rootViewController.view;
    if (!drawable || drawable.window != host || CGRectIsEmpty(drawable.bounds)) return false;
    TouchHLEGameText *view = objc_getAssociatedObject(host, &gameTextKey);
    // OpenGL's viewport origin is at the bottom left. The overlay lives in
    // UIKit points on the same output and follows any actual viewport change.
    if (!width || !height || !rect[2] || !rect[3] || (uint64_t)rect[0]+rect[2] > width
        || (uint64_t)rect[1]+rect[3] > height) {
        view.hidden = YES;
        return false;
    }
    CGRect viewport = CGRectMake((CGFloat)rect[0]/width, (CGFloat)(height-rect[1]-rect[3])/height,
                                 (CGFloat)rect[2]/width, (CGFloat)rect[3]/height);
    CGAffineTransform transform = touchhle_ios_screen_flipped() ? CGAffineTransformMakeRotation(M_PI) : CGAffineTransformIdentity;
    BOOL needsAttach = !view || view.superview != drawable;
    if (!needsAttach && !view.hidden && view.revision == revision
        && CGRectEqualToRect(view.normalizedViewport, viewport)
        && CGAffineTransformEqualToTransform(view.transform, transform)) return true;
    @autoreleasepool {
        if (!view) {
            view = makeTextView(styleJSON);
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
        view.hidden = NO;
        view.transform = transform;
        view.normalizedViewport = viewport;
        if (view.revision != revision) {
            setCardText(view.subtitle, subtitle, NO);
            setCardText(view.chapter, chapter, YES);
            setCardText(view.objective, objective, YES);
            view.revision = revision;
        }
        [view setNeedsLayout];
    }
    return true;
}

extern int touchhle_ios_trial_color_size(SDL_Window *window, int *width, int *height);

static char trialLabelKey;
static char trialLabelConstraintsKey;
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
        BOOL flipped = touchhle_ios_screen_flipped();
        CGAffineTransform transform = flipped ? CGAffineTransformMakeRotation(M_PI) : CGAffineTransformIdentity;
        BOOL attaching = label.superview != drawable;
        if (attaching || !CGAffineTransformEqualToTransform(label.transform, transform)) {
            NSArray<NSLayoutConstraint *> *previous = objc_getAssociatedObject(host, &trialLabelConstraintsKey);
            if (previous) [NSLayoutConstraint deactivateConstraints:previous];
            if (attaching) {
                [label removeFromSuperview];
                [drawable addSubview:label];
                objc_setAssociatedObject(host, &trialGeometryKey, nil, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
            }
            UILayoutGuide *safe = drawable.safeAreaLayoutGuide;
            NSArray<NSLayoutConstraint *> *constraints = flipped ? @[
                [label.trailingAnchor constraintEqualToAnchor:safe.trailingAnchor constant:-8],
                [label.bottomAnchor constraintEqualToAnchor:safe.bottomAnchor constant:-6],
                [label.leadingAnchor constraintGreaterThanOrEqualToAnchor:safe.leadingAnchor constant:8],
            ] : @[
                [label.leadingAnchor constraintEqualToAnchor:safe.leadingAnchor constant:8],
                [label.topAnchor constraintEqualToAnchor:safe.topAnchor constant:6],
                [label.trailingAnchor constraintLessThanOrEqualToAnchor:safe.trailingAnchor constant:-8],
            ];
            [NSLayoutConstraint activateConstraints:constraints];
            objc_setAssociatedObject(host, &trialLabelConstraintsKey, constraints, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
            label.transform = transform;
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
