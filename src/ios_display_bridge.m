/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
/*
 * Real UIWindowScene / drawable / safe-area snapshot for the iOS host.
 *
 * The Rust side samples this at startup and then at a low rate. Notification
 * callbacks only bump a generation; the snapshot values remain authoritative,
 * so a missed notification cannot leave stale geometry installed.
 */
#import <UIKit/UIKit.h>
#import <TargetConditionals.h>
#import <QuartzCore/QuartzCore.h>
#import <objc/runtime.h>
#include "SDL.h"
#include "SDL_syswm.h"
#include <math.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#include "ios_display_bridge.h"

static _Atomic uint32_t touchhleDisplayGeneration = 1;

void touchhle_ios_display_note_change(void) {
    atomic_fetch_add_explicit(&touchhleDisplayGeneration, 1, memory_order_relaxed);
}

uint32_t touchhle_ios_display_generation(void) {
    return atomic_load_explicit(&touchhleDisplayGeneration, memory_order_relaxed);
}

static void touchhleDisplayNotification(NSNotification *notification) {
    (void)notification;
    touchhle_ios_display_note_change();
}

__attribute__((constructor)) static void touchhleInstallDisplayObservers(void) {
    NSNotificationCenter *center = [NSNotificationCenter defaultCenter];
    NSArray<NSNotificationName> *names = @[
        UIDeviceOrientationDidChangeNotification,
        UIApplicationDidChangeStatusBarOrientationNotification,
        UIApplicationDidBecomeActiveNotification,
        UIApplicationWillEnterForegroundNotification,
        UIApplicationDidEnterBackgroundNotification,
        UIWindowDidBecomeKeyNotification,
        UIWindowDidBecomeVisibleNotification,
        UISceneDidActivateNotification,
        UISceneWillDeactivateNotification,
        UISceneWillConnectNotification,
        UISceneDidDisconnectNotification,
        UISceneDidEnterBackgroundNotification,
        UISceneWillEnterForegroundNotification,
    ];
    for (NSNotificationName name in names) {
        [center addObserverForName:name
                            object:nil
                             queue:nil
                        usingBlock:^(NSNotification *notification) {
                            touchhleDisplayNotification(notification);
                        }];
    }
}

static uint32_t touchhleHashPointer(const void *pointer) {
    uintptr_t value = (uintptr_t)pointer;
    uint32_t hash = 2166136261u;
    for (unsigned int i = 0; i < sizeof(value); i++) {
        hash ^= (uint32_t)((value >> (i * 8)) & 0xffu);
        hash *= 16777619u;
    }
    return hash;
}

static UIWindowScene *touchhleActiveWindowScene(void) {
    UIApplication *application = UIApplication.sharedApplication;
    UIScreen *mainScreen = UIScreen.mainScreen;
    UIWindowScene *fallback = nil;
    for (UIScene *item in application.connectedScenes) {
        if (![item isKindOfClass:[UIWindowScene class]]) continue;
        UIWindowScene *scene = (UIWindowScene *)item;
        if (scene.activationState != UISceneActivationStateForegroundActive) continue;
        if (!fallback) fallback = scene;
        if (mainScreen && scene.screen == mainScreen) return scene;
    }
    return fallback;
}

#if !TARGET_OS_TV
extern void UIKit_SetPrimaryWindowScene(UIWindowScene *scene);
#endif

void touchhle_ios_display_activate_scene(void) {
    @autoreleasepool {
#if !TARGET_OS_TV
        UIWindowScene *active = touchhleActiveWindowScene();
        if (!active) {
            for (UIWindow *window in UIApplication.sharedApplication.windows) {
                if (window.windowScene) {
                    active = window.windowScene;
                    break;
                }
            }
        }
        if (!active) {
            fprintf(stderr, "[IOSHost] play-source-scene active=null\n");
            return;
        }
        UIInterfaceOrientation orientation = UIInterfaceOrientationUnknown;
#if __IPHONE_OS_VERSION_MAX_ALLOWED >= 260000
        if (@available(iOS 26.0, *)) {
            orientation = active.effectiveGeometry.interfaceOrientation;
        } else
#endif
        {
            orientation = active.interfaceOrientation;
        }
        CGRect points = touchhle_ios_scene_bounds(active);
        CGRect native = active.screen ? active.screen.nativeBounds : CGRectZero;
        fprintf(stderr,
                "[IOSHost] play-source-scene scene=%p screen=%p main=%d state=%ld "
                "orientation=%ld points=%.0fx%.0f native=%.0fx%.0f statusBar=%ld\n",
                (__bridge void *)active, (__bridge void *)active.screen,
                active.screen == UIScreen.mainScreen ? 1 : 0,
                (long)active.activationState, (long)orientation,
                points.size.width, points.size.height,
                native.size.width, native.size.height,
                (long)UIApplication.sharedApplication.statusBarOrientation);
        UIKit_SetPrimaryWindowScene(active);
#else
        fprintf(stderr, "[IOSHost] play-source-scene unsupported tvOS\n");
#endif
    }
}

static UIWindow *touchhleResolveWindow(SDL_Window *sdl_window) {
    if (sdl_window) {
        SDL_SysWMinfo info;
        SDL_VERSION(&info.version);
        if (SDL_GetWindowWMInfo(sdl_window, &info) && info.subsystem == SDL_SYSWM_UIKIT) {
            UIWindow *window = info.info.uikit.window;
            if (window) return window;
        }
    }
    UIWindowScene *active = touchhleActiveWindowScene();
    if (active) {
        for (UIWindow *window in active.windows) {
            if (!window.hidden) return window;
        }
        for (UIWindow *window in active.windows) {
            return window;
        }
        /* The active scene can be foreground while the previous SDL window is
         * already gone. Do not fall through to a window owned by another
         * scene/screen; let the snapshot use the active scene bounds below. */
        return nil;
    }
    UIApplication *application = UIApplication.sharedApplication;
    for (UIWindow *window in application.windows) {
        if (window.isKeyWindow) return window;
    }
    for (UIWindow *window in application.windows) {
        return window;
    }
    return nil;
}

CGRect touchhle_ios_scene_bounds(UIWindowScene *scene) {
    if (!scene) return CGRectZero;
#if __IPHONE_OS_VERSION_MAX_ALLOWED >= 260000
    if (@available(iOS 26.0, *)) {
        CGRect bounds = scene.effectiveGeometry.coordinateSpace.bounds;
        if (!CGRectIsEmpty(bounds)) return bounds;
    }
#endif
    return scene.coordinateSpace.bounds;
}

static UIInterfaceOrientation touchhleResolveOrientation(UIWindow *window, UIWindowScene *active) {
    UIWindowScene *scene = window.windowScene ?: active;
    if (scene) {
#if __IPHONE_OS_VERSION_MAX_ALLOWED >= 260000
        if (@available(iOS 26.0, *)) {
            return scene.effectiveGeometry.interfaceOrientation;
        }
#endif
        return scene.interfaceOrientation;
    }
    return UIApplication.sharedApplication.statusBarOrientation;
}

static int display_snapshot(SDL_Window *sdl_window, UIWindow *play_window,
                            TouchHLEDisplaySnapshot *out) {
    if (!out) return -1;
    memset(out, 0, sizeof(*out));
    out->version = 1;
    out->generation = touchhle_ios_display_generation();

    @autoreleasepool {
        UIWindow *window = play_window ?: touchhleResolveWindow(sdl_window);
        UIWindowScene *active = window ? nil : touchhleActiveWindowScene();
        UIWindowScene *scene = window.windowScene ?: active;
        UIScreen *screen = window.screen ?: scene.screen ?: UIScreen.mainScreen;
        if (play_window && (!scene || scene.screen != screen ||
                            scene.activationState != UISceneActivationStateForegroundActive)) {
            return -1;
        }
        if (!screen) return -1;

        CGRect native = screen.nativeBounds;
        // At Play the launcher SDL view may still have the previous layout.
        // Use the owning scene's full point extent and the same screen's scale.
        CGRect bounds = window && !play_window ? window.bounds
            : (scene ? touchhle_ios_scene_bounds(scene) : screen.bounds);
        UIEdgeInsets safe = window ? window.safeAreaInsets : UIEdgeInsetsZero;
        CGFloat native_scale = screen.nativeScale > 0.0 ? screen.nativeScale : 1.0;
        CGFloat content_scale = window && window.contentScaleFactor > 0.0
            ? window.contentScaleFactor
            : native_scale;

        int drawable_width = 0;
        int drawable_height = 0;
        if (sdl_window) {
            SDL_GL_GetDrawableSize(sdl_window, &drawable_width, &drawable_height);
        }
        if (drawable_width <= 0 || drawable_height <= 0) {
            drawable_width = (int)llround(bounds.size.width * native_scale);
            drawable_height = (int)llround(bounds.size.height * native_scale);
        }
        if (drawable_width <= 0 || drawable_height <= 0) return -1;

        out->scene_available = scene != nil ? 1u : 0u;
        out->orientation = (uint32_t)touchhleResolveOrientation(window, scene);
        out->display_id = touchhleHashPointer(screen) ^ touchhleHashPointer(scene);
        out->panel_width = (uint32_t)llround(fabs(native.size.width));
        out->panel_height = (uint32_t)llround(fabs(native.size.height));
        out->drawable_width = (uint32_t)drawable_width;
        out->drawable_height = (uint32_t)drawable_height;
        out->point_width = (uint32_t)llround(fabs(bounds.size.width));
        out->point_height = (uint32_t)llround(fabs(bounds.size.height));
        out->native_scale = (float)native_scale;
        out->content_scale = (float)content_scale;
        out->safe_top = (float)safe.top;
        out->safe_left = (float)safe.left;
        out->safe_bottom = (float)safe.bottom;
        out->safe_right = (float)safe.right;
    }
    return 0;
}

int touchhle_ios_display_snapshot(SDL_Window *window, TouchHLEDisplaySnapshot *out) {
    return display_snapshot(window, nil, out);
}

int touchhle_ios_display_capture_play(UIWindow *window, TouchHLEDisplaySnapshot *out) {
    if (!window) return -1;
    return display_snapshot(NULL, window, out);
}

// The controller focus belongs to the SDL game window. A CALayer does not
// intercept UIKit touches or become the SDL view's drawable.
void touchhle_ios_gamepad_focus(SDL_Window *sdlWindow, float x, float y,
                                float width, float height) {
    if (!sdlWindow || ![NSThread isMainThread]) return;
    SDL_SysWMinfo info;
    SDL_VERSION(&info.version);
    if (!SDL_GetWindowWMInfo(sdlWindow, &info) || info.subsystem != SDL_SYSWM_UIKIT) return;
    UIWindow *window = info.info.uikit.window;
    if (!window) return;

    static char layerKey;
    CALayer *focus = objc_getAssociatedObject(window, &layerKey);
    if (!(width > 0.f && height > 0.f) || !isfinite(x) || !isfinite(y)
        || !isfinite(width) || !isfinite(height)) {
        if (focus) [focus removeFromSuperlayer];
        return;
    }
    if (!focus) {
        focus = [CALayer layer];
        focus.borderWidth = 2.0;
        focus.cornerRadius = 5.0;
        focus.borderColor = [UIColor colorWithRed:0.35 green:0.95 blue:1.0 alpha:0.95].CGColor;
        focus.zPosition = 900;
        objc_setAssociatedObject(window, &layerKey, focus, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
    }
    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    CGRect bounds = window.bounds;
    CGRect target = CGRectMake(x * bounds.size.width, y * bounds.size.height,
                               width * bounds.size.width, height * bounds.size.height);
    CGRect clipped = CGRectIntersection(bounds, target);
    focus.hidden = CGRectIsEmpty(clipped) || CGRectIsNull(clipped);
    if (!focus.hidden) focus.frame = clipped;
    if (!focus.superlayer) [window.layer addSublayer:focus];
    [CATransaction commit];
}
