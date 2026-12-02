/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */
#import <UIKit/UIKit.h>
#include "SDL.h"
#include "SDL_syswm.h"
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>

int32_t touchhle_ios_fps_limit_preference(void) {
    @autoreleasepool {
        id preference = [[NSUserDefaults standardUserDefaults] objectForKey:@"DSHostFrameRateLimit"];
        if (![preference isKindOfClass:[NSNumber class]])
            return 0;
        // Keep unexpected values from being truncated into a valid setting.
        double value = [preference doubleValue];
        if (!(value >= INT32_MIN && value <= INT32_MAX))
            return 0;
        int32_t integer = (int32_t)value;
        return value == integer ? integer : 0;
    }
}

@interface TouchHLESettingsButton : UIButton
- (void)openHostSettings;
@end

@implementation TouchHLESettingsButton
- (void)openHostSettings {
    NSURL *url = [NSURL URLWithString:UIApplicationOpenSettingsURLString];
    if (url)
        [[UIApplication sharedApplication] openURL:url options:@{} completionHandler:nil];
}
@end

static UIView *touchhle_ios_landing_view(void *raw) {
    SDL_SysWMinfo info;
    SDL_VERSION(&info.version);
    if (!raw || !SDL_GetWindowWMInfo((SDL_Window *)raw, &info) || info.subsystem != SDL_SYSWM_UIKIT)
        return nil;
    UIWindow *window = info.info.uikit.window;
    return window.rootViewController.view;
}

bool touchhle_ios_landing_update_settings(void *raw, const char *subtitle) {
    @autoreleasepool {
        for (UIView *subview in touchhle_ios_landing_view(raw).subviews) {
            if ([subview isKindOfClass:[TouchHLESettingsButton class]]) {
                UIButton *button = (UIButton *)subview;
                UIButtonConfiguration *configuration = button.configuration;
                configuration.subtitle = [NSString stringWithUTF8String:subtitle];
                button.configuration = configuration;
                return true;
            }
        }
    }
    return false;
}

bool touchhle_ios_landing_install(void *raw, const char *text, const char *subtitle) {
    UIView *view = touchhle_ios_landing_view(raw);
    if (!view) return false;
    @autoreleasepool {
        UILabel *label = [[UILabel alloc] init];
        label.translatesAutoresizingMaskIntoConstraints = NO;
        label.numberOfLines = 0;
        label.textAlignment = NSTextAlignmentCenter;
        label.textColor = [UIColor whiteColor];
        label.backgroundColor = [UIColor clearColor];
        label.font = [UIFont systemFontOfSize:25 weight:UIFontWeightMedium];
        label.text = [NSString stringWithUTF8String:text];

        TouchHLESettingsButton *button = [[TouchHLESettingsButton alloc] initWithFrame:CGRectZero];
        button.translatesAutoresizingMaskIntoConstraints = NO;
        UIButtonConfiguration *configuration = [UIButtonConfiguration plainButtonConfiguration];
        configuration.title = @"Host Settings";
        configuration.subtitle = [NSString stringWithUTF8String:subtitle];
        configuration.baseForegroundColor = [UIColor systemCyanColor];
        button.configuration = configuration;
        button.accessibilityIdentifier = @"host-settings-button";
        button.accessibilityHint = @"Opens this app's page in iOS Settings";
        [button addTarget:button action:@selector(openHostSettings)
            forControlEvents:UIControlEventPrimaryActionTriggered];

        [view addSubview:label];
        [view addSubview:button];
        UILayoutGuide *safe = view.safeAreaLayoutGuide;
        // Keep the instructions centered when there is space. Move them up
        // when the footer needs room, including in landscape.
        NSLayoutConstraint *centerMessage = [label.centerYAnchor constraintEqualToAnchor:view.centerYAnchor];
        centerMessage.priority = UILayoutPriorityDefaultLow;
        [NSLayoutConstraint activateConstraints:@[
            [label.leadingAnchor constraintEqualToAnchor:safe.leadingAnchor constant:32],
            [label.trailingAnchor constraintEqualToAnchor:safe.trailingAnchor constant:-32],
            [label.topAnchor constraintGreaterThanOrEqualToAnchor:safe.topAnchor constant:12],
            [label.bottomAnchor constraintLessThanOrEqualToAnchor:button.topAnchor constant:-8],
            centerMessage,
            [button.centerXAnchor constraintEqualToAnchor:safe.centerXAnchor],
            [button.leadingAnchor constraintGreaterThanOrEqualToAnchor:safe.leadingAnchor constant:16],
            [button.trailingAnchor constraintLessThanOrEqualToAnchor:safe.trailingAnchor constant:-16],
            [button.bottomAnchor constraintEqualToAnchor:safe.bottomAnchor constant:-12],
            [button.heightAnchor constraintGreaterThanOrEqualToConstant:44],
        ]];
        [button release];
        [label release];
    }
    return true;
}

// SDL 2.26 gives every GL context its own UIKit view. Its MakeCurrent keeps
// the old attachment when that context already belongs to this SDL window.
// Presenting the compositor must restore that context's view before querying
// the window framebuffer, rather than drawing to the last-created guest view.
@protocol TouchHLESDLContextView <NSObject>
- (id)sdlView;
@end
@protocol TouchHLESDLWindowView <NSObject>
- (void)setSDLWindow:(SDL_Window *)window;
@end

int touchhle_ios_activate_current_view(SDL_Window *window) {
    @autoreleasepool {
        id context = (id)SDL_GL_GetCurrentContext();
        if (!context || ![context respondsToSelector:@selector(sdlView)])
            return SDL_SetError("Current UIKit GL context has no SDL view");
        UIView *view = [(id<TouchHLESDLContextView>)context sdlView];
        SDL_SysWMinfo info;
        SDL_VERSION(&info.version);
        if (!window || !SDL_GetWindowWMInfo(window, &info) || info.subsystem != SDL_SYSWM_UIKIT)
            return SDL_SetError("Current GL view requires its UIKit SDL window");
        if (!view || ![view respondsToSelector:@selector(setSDLWindow:)])
            return SDL_SetError("Current UIKit drawable is not an SDL window view");
        if (info.info.uikit.window.rootViewController.view == view)
            return 0;
        // Keep the offscreen view alive while SDL removes/reinserts its owner.
        [view retain];
        [(id<TouchHLESDLWindowView>)view setSDLWindow:NULL];
        [(id<TouchHLESDLWindowView>)view setSDLWindow:window];
        [view release];
        if (info.info.uikit.window.rootViewController.view != view)
            return SDL_SetError("SDL failed to restore the current GL drawable view");
        fprintf(stderr, "[IOSHost] restored active SDL GL view before window presentation\n");
        return 0;
    }
}
