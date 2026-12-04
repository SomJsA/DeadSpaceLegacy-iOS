/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
#import <UIKit/UIKit.h>
#import <objc/runtime.h>
#include "SDL.h"
#include <stdbool.h>
#include <stdint.h>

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
