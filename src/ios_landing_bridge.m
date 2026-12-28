/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */
#import <UIKit/UIKit.h>
#import <WebKit/WebKit.h>
#import <OpenGLES/EAGL.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>
#import <TargetConditionals.h>
#import <objc/runtime.h>
#include "SDL.h"
#include "SDL_syswm.h"
#include "ios_display_bridge.h"
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <mach/mach.h>
#include <stddef.h>

// Deliver UIKit events and geometry updates while Rust owns the main loop.
void touchhle_ios_pump_runloop(double seconds) {
    if (seconds <= 0.0) return;
    CFRunLoopRunInMode(kCFRunLoopDefaultMode, seconds, false);
}

uintptr_t touchhle_ios_eagl_sharegroup(void) {
    return (uintptr_t)(__bridge void *)[EAGLContext currentContext].sharegroup;
}

bool touchhle_ios_perf_memory(uint64_t *resident, uint64_t *footprint) {
    task_vm_info_data_t info = {0};
    mach_msg_type_number_t count = TASK_VM_INFO_COUNT;
    kern_return_t result = task_info(mach_task_self(), TASK_VM_INFO, (task_info_t)&info, &count);
    size_t required_bytes = offsetof(task_vm_info_data_t, phys_footprint) + sizeof(info.phys_footprint);
    if (result != KERN_SUCCESS || count * sizeof(integer_t) < required_bytes)
        return false;
    *resident = info.resident_size;
    *footprint = info.phys_footprint;
    return true;
}

int32_t touchhle_ios_perf_thermal_state(void) {
    @autoreleasepool {
        return (int32_t)NSProcessInfo.processInfo.thermalState;
    }
}

bool touchhle_ios_perf_low_power_mode_enabled(void) {
    @autoreleasepool {
        return [NSProcessInfo.processInfo isLowPowerModeEnabled];
    }
}

static NSString *const nativeEffectsKey = @"DSHostAdvancedLighting";
static NSString *const textLayersKey = @"DSHostTextLayers";
static NSString *const hdLanguageKey = @"DSHostHDTextLanguage";
static NSString *const launcherLanguageKey = @"DSHostLauncherLanguage";
static NSString *const frameDumpKey = @"DSHostFrameDump";
static bool frameDumpAvailable;
void touchhle_ios_allow_frame_dump_control(void) { frameDumpAvailable = true; }
static NSString *const subtitleStyleKey = @"DSHostSubtitleStyle";
static NSString *const renderEdgeKey = @"DSHostRenderEdge";
static NSString *const padGyroKey = @"DSHostPadGyro";
static NSString *const audioBlocksKey = @"DSHostAudioBlocks";
static NSString *const padRumbleKey = @"DSHostPadRumble";
static NSString *const showFPSKey = @"DSHostShowFPS";
static NSString *const orientationModeKey = @"DSHostOrientationMode";
static NSString *const resolutionModeKey = @"DSHostResolutionMode";
static NSString *const renderScaleKey = @"DSHostRenderScale";
static NSString *const supersampleKey = @"DSHostSupersamplePercent";
static NSString *const msaaKey = @"DSHostMSAASamples";
static NSString *const anisoKey = @"DSHostAnisotropy";

static NSNumber *numberPreference(NSString *key, NSArray<NSNumber *> *values, NSInteger preset) {
    id stored = [[NSUserDefaults standardUserDefaults] objectForKey:key];
    return [values containsObject:stored ?: NSNull.null] ? stored : @(preset);
}

enum {
    HostLandscapeOnly,
    HostPortraitOnly,
    HostUnrestricted,
};

static BOOL host_inner_display(UIScreen *screen) {
    CGSize pixels = screen.nativeBounds.size;
    // Duo advertises different native extents for its two panels, even when
    // the UIWindowScene stays the same. The inner panel uses its natural pose.
    return MIN(pixels.width, pixels.height) == 2007 &&
           MAX(pixels.width, pixels.height) == 2853;
}

// Called by SDL's application, scene and window controller. Return zero when
// the display feature is disabled so SDL uses its legacy orientation rules.
NSUInteger touchhle_ios_host_orientation_mask(UIWindowScene *scene) {
    const char *display = getenv("TOUCHHLE_IOS_DISPLAY");
    if (display && strcmp(display, "0") == 0) return 0;
    NSInteger mode = numberPreference(orientationModeKey, @[@0, @1, @2], 0).integerValue;
    BOOL phone = UIDevice.currentDevice.userInterfaceIdiom == UIUserInterfaceIdiomPhone;
    UIInterfaceOrientationMask portrait = phone ? UIInterfaceOrientationMaskPortrait :
        (UIInterfaceOrientationMaskPortrait | UIInterfaceOrientationMaskPortraitUpsideDown);
    switch (mode) {
        case HostPortraitOnly: return portrait;
        case HostUnrestricted: return portrait | UIInterfaceOrientationMaskLandscape;
        default:
            if (host_inner_display(scene ? scene.screen : UIScreen.mainScreen)) {
                return portrait | UIInterfaceOrientationMaskLandscape;
            }
            return UIInterfaceOrientationMaskLandscape;
    }
}

uint32_t touchhle_ios_resolution_mode(void) {
    return numberPreference(resolutionModeKey, @[@0, @1, @2], 0).unsignedIntValue;
}

uint32_t touchhle_ios_render_scale(void) {
    return numberPreference(renderScaleKey, @[@1, @2, @3, @4], 2).unsignedIntValue;
}

uint32_t touchhle_ios_render_edge(void) {
    return numberPreference(renderEdgeKey, @[@0,@480,@540,@720,@900,@1080,@1440], 0).unsignedIntValue;
}

uint32_t touchhle_ios_audio_blocks(void) {
    return numberPreference(audioBlocksKey, @[@6,@4,@3], 6).unsignedIntValue;
}

bool touchhle_ios_pad_gyro(void) {
    return numberPreference(padGyroKey, @[@0,@1], 0).boolValue;
}

bool touchhle_ios_classic_hd(void) {
    return numberPreference(subtitleStyleKey, @[@0,@1], 0).boolValue;
}

uint32_t touchhle_ios_supersample(void) {
    return numberPreference(supersampleKey, @[@100, @125, @150, @175, @200], 100).unsignedIntValue;
}

uint32_t touchhle_ios_msaa_samples(void) {
    if ([[NSUserDefaults standardUserDefaults] integerForKey:msaaKey] == 8)
        [[NSUserDefaults standardUserDefaults] setInteger:4 forKey:msaaKey];
    return numberPreference(msaaKey, @[@1, @2, @4], 1).unsignedIntValue;
}

uint32_t touchhle_ios_anisotropy(void) {
    return numberPreference(anisoKey, @[@1, @2, @4, @8, @16], 1).unsignedIntValue;
}

// Controller vibration is opt-in, separate from iPhone haptics.
bool touchhle_ios_pad_rumble(void) {
    return [[NSUserDefaults standardUserDefaults] boolForKey:padRumbleKey];
}

bool touchhle_ios_show_fps(void) {
    return [[NSUserDefaults standardUserDefaults] boolForKey:showFPSKey];
}

extern uint32_t touchhle_ios_resolve_language(const char *tag, int32_t preference);

static NSString *launcherLanguageOverride(void) {
    id value = [[NSUserDefaults standardUserDefaults] objectForKey:launcherLanguageKey];
    return [value isEqual:@"en"] || [value isEqual:@"zh"] ? value : nil;
}

static uint32_t resolvedLanguage(int32_t preference) {
    NSString *tag = launcherLanguageOverride() ?: [NSLocale preferredLanguages].firstObject;
    return touchhle_ios_resolve_language(tag.UTF8String, preference);
}

bool touchhle_ios_text_is_chinese(void) {
    return resolvedLanguage(-1) == 0;
}

uint32_t touchhle_ios_text_preferences(void) {
    @autoreleasepool {
        id legacy = [[NSUserDefaults standardUserDefaults] objectForKey:textLayersKey];
        // R4D saved three individual bits. Keep an explicit off across upgrades.
        return ![legacy isKindOfClass:NSNumber.class] || [legacy integerValue] != 0 ? 7 : 0;
    }
}

// Missing is automatic. The number zero is an explicit Chinese choice.
static int32_t gameLanguagePreference(void) {
    return numberPreference(hdLanguageKey, @[@0, @1, @2, @3, @4, @5, @6, @7], -1).intValue;
}

uint32_t touchhle_ios_hd_language(void) {
    @autoreleasepool {
        return resolvedLanguage(gameLanguagePreference());
    }
}

bool touchhle_ios_advanced_lighting_preference(void) {
    @autoreleasepool {
        NSUserDefaults *defaults = [NSUserDefaults standardUserDefaults];
        return [defaults objectForKey:nativeEffectsKey] == nil || [defaults boolForKey:nativeEffectsKey];
    }
}

int32_t touchhle_ios_fps_limit_preference(void) {
    @autoreleasepool {
        id preference = [[NSUserDefaults standardUserDefaults] objectForKey:@"DSHostFrameRateLimit"];
        if (preference == nil)
            return 60;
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

@interface TouchHLEHostOverlay : UIView <UIDocumentPickerDelegate>
@property(nonatomic, retain) UIButton *play;
@property(nonatomic, retain) UIButton *importGame;
@property(nonatomic, retain) UIButton *saves;
@property(nonatomic, retain) UILabel *messageLabel;
@property(nonatomic, retain) UISwitch *hdText;
@property(nonatomic, retain) UIButton *hdLanguage;
@property(nonatomic, retain) UISwitch *lighting;
@property(nonatomic, retain) UISwitch *showFPS;
@property(nonatomic, retain) UISwitch *padRumble;
@property(nonatomic, retain) UILabel *displayStatus;
@property(nonatomic, retain) UIButton *resolutionMode;
@property(nonatomic, retain) UIButton *renderScale;
@property(nonatomic, retain) UIButton *marker;
@property(nonatomic, retain) UIButton *supersampling;
@property(nonatomic, retain) UIButton *subtitleStyle;
@property(nonatomic, retain) UIButton *renderEdge;
@property(nonatomic, retain) UIButton *padGyro;
@property(nonatomic, retain) UIButton *audioBlocks;
@property(nonatomic, retain) UIButton *msaa;
@property(nonatomic, retain) UIButton *anisotropy;
@property(nonatomic, retain) UIStackView *page;
@property(nonatomic, retain) UIStackView *navigation;
@property(nonatomic, copy) NSString *pickedPath;
@property(nonatomic) BOOL playRequested;
@property(nonatomic) BOOL testSavesRequested;
@property(nonatomic) int32_t folderAction;
- (void)chooseGame;
- (void)startGame;
- (void)chooseFolder:(int32_t)action;
- (void)confirmTestSaveImport;
@end

static BOOL launcherSettingsDirty;
static BOOL launcherLanguageDirty;
static bool landing_diagnostics_enabled(void);
static bool includedGamePresent;
static bool localGamePresent;
static int32_t gameSourceRequest;
static int32_t saveSlotRequest = -1;

static NSData *saveChangeJSON;
static uint32_t saveChangeSlot;
static NSURL *selectedFolder;
static int32_t selectedFolderAction;

typedef struct {
    int32_t fps;
    int32_t tier;
    uint32_t text_layers;
    uint32_t advanced_lighting;
    uint32_t hd_language;
    uint32_t show_fps;
    uint32_t resolution_mode;
    uint32_t render_scale;
    uint32_t msaa_samples;
    uint32_t anisotropy;
    uint32_t supersample;
} TouchHLEPortablePreferences;

typedef bool (*TouchHLEFolderAccess)(const char *, void *);
static NSString *const textureTierKey = @"DSTextureTier";

static NSArray<NSNumber *> *textureTiers(void) {
    NSUserDefaults *defaults = [NSUserDefaults standardUserDefaults];
    if ([[defaults objectForKey:textureTierKey] isEqual:@6])
        [defaults setInteger:4 forKey:textureTierKey];
    return @[@0, @2, @4];
}

static NSString *localized(NSString *english, NSString *chinese) {
    return touchhle_ios_text_is_chinese() ? chinese : english;
}

static UIColor *launcherColor(unsigned int rgb) {
    return [UIColor colorWithRed:((rgb >> 16) & 255) / 255.0
                           green:((rgb >> 8) & 255) / 255.0
                            blue:(rgb & 255) / 255.0 alpha:1];
}

// Shared palette with the Android launcher.
static const unsigned int launcherBackground = 0x070b11;
static const unsigned int launcherPanel = 0x0c151e;
static const unsigned int launcherAlt = 0x11202b;
static const unsigned int launcherLine = 0x27414f;
static const unsigned int launcherAccent = 0x66e0e8;
static const unsigned int launcherText = 0xebf7f9;

static UIMenu *numberMenu(NSString *title, NSString *key, NSArray<NSString *> *labels,
                          NSArray<NSNumber *> *values, NSInteger preset) {
    NSUserDefaults *defaults = [NSUserDefaults standardUserDefaults];
    NSNumber *selected = numberPreference(key, values, preset);
    NSMutableArray<UIAction *> *choices = [NSMutableArray arrayWithCapacity:values.count];
    for (NSUInteger index = 0; index < values.count; index++) {
        NSNumber *value = values[index];
        UIAction *choice = [UIAction actionWithTitle:labels[index] image:nil identifier:nil
            handler:^(UIAction *action) {
                (void)action;
                [defaults setObject:value forKey:key];
                launcherSettingsDirty = YES;
            }];
        choice.state = [selected isEqual:value] ? UIMenuElementStateOn : UIMenuElementStateOff;
        [choices addObject:choice];
    }
    return [UIMenu menuWithTitle:title children:choices];
}

static NSArray<NSString *> *hdLanguageLabels(void) {
    return @[@"中文 - 贴吧汉化组", @"English - Original", @"Français - Original",
        @"Deutsch - Original", @"Italiano - Original", @"한국어 - Original", @"Español - Original",
        localized(@"日本語 - original placeholders; uses English", @"日本語 - 原包为占位文本，使用 English")];
}

static void refreshHDLanguage(UIButton *button) {
    UIButtonConfiguration *configuration = button.configuration;
    NSString *selected = hdLanguageLabels()[touchhle_ios_hd_language()];
    configuration.title = gameLanguagePreference() < 0
        ? [NSString stringWithFormat:localized(@"Auto · %@", @"自动 · %@"), selected] : selected;
    button.configuration = configuration;
}

static UIButton *launcherButton(NSString *title, NSString *identifier, BOOL primary) {
    UIButton *button = [UIButton buttonWithType:UIButtonTypeSystem];
    UIButtonConfiguration *configuration = [UIButtonConfiguration filledButtonConfiguration];
    configuration.title = title;
    configuration.baseForegroundColor = launcherColor(primary ? launcherBackground : launcherText);
    configuration.baseBackgroundColor = launcherColor(primary ? launcherAccent : launcherAlt);
    UIBackgroundConfiguration *background = configuration.background;
    background.strokeColor = launcherColor(primary ? launcherAccent : launcherLine);
    background.strokeWidth = 1;
    background.cornerRadius = 7;
    configuration.background = background;
    configuration.titleLineBreakMode = NSLineBreakByWordWrapping;
    configuration.contentInsets = NSDirectionalEdgeInsetsMake(5, 4, 5, 4);
    configuration.titleTextAttributesTransformer = ^NSDictionary *(NSDictionary *attributes) {
        NSMutableDictionary *updated = [NSMutableDictionary dictionaryWithDictionary:attributes];
        updated[NSFontAttributeName] = [UIFont systemFontOfSize:14 weight:UIFontWeightSemibold];
        return updated;
    };
    button.configuration = configuration;
    button.accessibilityIdentifier = identifier;
    [button.heightAnchor constraintGreaterThanOrEqualToConstant:44].active = YES;
    return button;
}

static void setGraphicsMenu(UIButton *button, NSString *title, NSString *key,
                            NSArray<NSString *> *labels, NSArray<NSNumber *> *values, NSInteger preset) {
    NSNumber *value = numberPreference(key, values, preset);
    UIButtonConfiguration *configuration = button.configuration;
    configuration.title = [NSString stringWithFormat:@"%@ · %@", title, labels[[values indexOfObject:value]]];
    button.configuration = configuration;
    button.showsMenuAsPrimaryAction = YES;
    button.menu = numberMenu(title, key, labels, values, preset);
}

static void refreshGraphicsMenus(TouchHLEHostOverlay *overlay) {
    setGraphicsMenu(overlay.resolutionMode, localized(@"Resolution mode", @"分辨率模式"), resolutionModeKey,
        @[localized(@"Smart (default)", @"智能（默认）"), localized(@"Original 3:2", @"原味 3:2"),
          localized(@"Custom", @"自定义")], @[@0, @1, @2], 0);
    setGraphicsMenu(overlay.renderScale, localized(@"Render Scale", @"渲染倍数"), renderScaleKey,
        @[@"1×", @"2×", @"3×", @"4×"], @[@1, @2, @3, @4], 2);
    overlay.renderScale.enabled = touchhle_ios_resolution_mode() == 2;
    setGraphicsMenu(overlay.supersampling, localized(@"Supersampling", @"超采样"), supersampleKey,
        @[localized(@"1× (default)", @"1×（默认）"), localized(@"1.25× (recommended)", @"1.25×（推荐）"),
          @"1.5×", @"1.75×", @"2×"], @[@100, @125, @150, @175, @200], 100);
    setGraphicsMenu(overlay.renderEdge, localized(@"Render short edge", @"渲染短边"), renderEdgeKey,
        @[localized(@"Use supersampling", @"沿用超采样"), @"480 px", @"540 px", @"720 px", @"900 px", @"1080 px", @"1440 px"],
        @[@0,@480,@540,@720,@900,@1080,@1440], 0);
    overlay.supersampling.enabled = touchhle_ios_render_edge() == 0;
    setGraphicsMenu(overlay.subtitleStyle, localized(@"HD subtitle style", @"高清字幕样式"), subtitleStyleKey,
        @[localized(@"Current HD", @"当前高清"), localized(@"Classic HD", @"仿原版")], @[@0,@1], 0);
    overlay.subtitleStyle.enabled = overlay.hdText.on;
    setGraphicsMenu(overlay.padGyro, localized(@"Controller gyro aiming", @"手柄陀螺仪瞄准"), padGyroKey,
        @[localized(@"Off", @"关"), localized(@"On", @"开")], @[@0,@1], 0);
    setGraphicsMenu(overlay.audioBlocks, localized(@"Audio buffer", @"音频缓冲"), audioBlocksKey,
        @[localized(@"Standard (6)", @"标准（6 块）"), localized(@"Short (4)", @"较短（4 块）"),
          localized(@"Shortest (3)", @"最短（3 块）")], @[@6,@4,@3], 6);
    (void)touchhle_ios_msaa_samples();
    setGraphicsMenu(overlay.msaa, localized(@"Antialiasing (MSAA)", @"抗锯齿（MSAA）"), msaaKey,
        @[localized(@"Off", @"关闭"), @"2×", @"4×"], @[@1, @2, @4], 1);
    setGraphicsMenu(overlay.anisotropy, localized(@"Anisotropic Filtering", @"各向异性过滤"), anisoKey,
        @[localized(@"Off", @"关闭"), @"2×", @"4×", @"8×", @"16×"], @[@1, @2, @4, @8, @16], 1);
}

static UILabel *launcherLabel(NSString *text, CGFloat size, unsigned int color, UIFontWeight weight) {
    UILabel *label = [[[UILabel alloc] init] autorelease];
    label.numberOfLines = 0;
    label.text = text;
    label.font = [UIFont systemFontOfSize:size weight:weight];
    label.textColor = launcherColor(color);
    return label;
}

static UIStackView *launcherSection(NSString *title, NSArray<UIView *> *rows) {
    UILabel *heading = launcherLabel(title, 15, launcherAccent, UIFontWeightSemibold);
    heading.accessibilityTraits |= UIAccessibilityTraitHeader;
    UIStackView *section = [[[UIStackView alloc] initWithArrangedSubviews:
        [@[heading] arrayByAddingObjectsFromArray:rows]] autorelease];
    section.axis = UILayoutConstraintAxisVertical;
    section.spacing = 6;
    section.layoutMarginsRelativeArrangement = YES;
    section.layoutMargins = UIEdgeInsetsMake(12, 14, 12, 14);
    section.backgroundColor = launcherColor(launcherPanel);
    section.layer.borderWidth = 1;
    section.layer.borderColor = launcherColor(launcherLine).CGColor;
    section.layer.cornerRadius = 8;
    return section;
}

static UIView *launcherSwitchRow(NSString *title, UISwitch *control) {
    UILabel *label = launcherLabel(title, 14, launcherText, UIFontWeightSemibold);
    [control setContentCompressionResistancePriority:UILayoutPriorityRequired forAxis:UILayoutConstraintAxisHorizontal];
    control.onTintColor = launcherColor(launcherAccent);
    control.accessibilityLabel = title;
    UIStackView *row = [[[UIStackView alloc] initWithArrangedSubviews:@[label, control]] autorelease];
    row.alignment = UIStackViewAlignmentCenter;
    row.spacing = 12;
    return row;
}

static UIButton *launcherSectionButton(NSString *title, UIScrollView *scroll, UIView *section) {
    UIButton *button = launcherButton(title, nil, NO);
    __block UIScrollView *target = scroll;
    [button addAction:[UIAction actionWithHandler:^(UIAction *action) {
        (void)action;
        CGRect row = [section convertRect:section.bounds toView:target];
        CGFloat limit = MAX(0, target.contentSize.height - CGRectGetHeight(target.bounds));
        [target setContentOffset:CGPointMake(0, MAX(0, MIN(limit, CGRectGetMinY(row) - 8))) animated:YES];
    }] forControlEvents:UIControlEventPrimaryActionTriggered];
    return button;
}


static NSString *const guideRelease = @"R8.5";
static NSString *const guideSeenKey = @"DSGraphicsGuideSeen";
extern const unsigned char *touchhle_graphics_guide(size_t *length);

@interface DSGraphicsGuide : UIViewController
@end
@implementation DSGraphicsGuide
- (void)closeGuide {
    [self dismissViewControllerAnimated:YES completion:nil];
}
- (void)loadView {
    WKWebViewConfiguration *config = [[[WKWebViewConfiguration alloc] init] autorelease];
    config.websiteDataStore = [WKWebsiteDataStore nonPersistentDataStore];
    config.defaultWebpagePreferences.allowsContentJavaScript = NO;
    WKWebView *page = [[[WKWebView alloc] initWithFrame:CGRectZero configuration:config] autorelease];
    page.opaque = NO;
    page.backgroundColor = launcherColor(0x07121c);
    page.scrollView.backgroundColor = page.backgroundColor;
    self.view = page;
    self.title = localized(@"Graphics guide", @"画质说明");
    self.navigationItem.rightBarButtonItem = [[[UIBarButtonItem alloc]
        initWithTitle:localized(@"Close", @"关闭") style:UIBarButtonItemStyleDone
        target:self action:@selector(closeGuide)] autorelease];
    size_t len = 0;
    const unsigned char *bytes = touchhle_graphics_guide(&len);
    NSString *html = [[[NSString alloc] initWithBytes:bytes length:len encoding:NSUTF8StringEncoding] autorelease];
    if (touchhle_ios_text_is_chinese())
        html = [html stringByReplacingOccurrencesOfString:@"lang=\"en\"" withString:@"lang=\"zh\""];
    [page loadHTMLString:html baseURL:nil];
}
@end

static void showGraphicsGuide(TouchHLEHostOverlay *overlay, BOOL automatic) {
    UIViewController *host = overlay.window.rootViewController;
    if (!host || host.presentedViewController || overlay.hidden) return;
    NSUserDefaults *prefs = [NSUserDefaults standardUserDefaults];
    if (automatic && [[prefs stringForKey:guideSeenKey] isEqual:guideRelease]) return;
    DSGraphicsGuide *guide = [[[DSGraphicsGuide alloc] init] autorelease];
    UINavigationController *nav = [[[UINavigationController alloc] initWithRootViewController:guide] autorelease];
    nav.overrideUserInterfaceStyle = UIUserInterfaceStyleDark;
    nav.modalPresentationStyle = UIModalPresentationPageSheet;
    [host presentViewController:nav animated:YES completion:^{
        [prefs setObject:guideRelease forKey:guideSeenKey];
    }];
}

@implementation TouchHLEHostOverlay
- (void)openGraphicsGuide { showGraphicsGuide(self, NO); }

- (void)checkGraphicsGuide:(NSNotification *)notification {
    (void)notification;
    dispatch_async(dispatch_get_main_queue(), ^{
        if (self.window && self.importGame.enabled &&
            self.window.windowScene.activationState == UISceneActivationStateForegroundActive)
            showGraphicsGuide(self, YES);
    });
}

- (void)dealloc {
    [[NSNotificationCenter defaultCenter] removeObserver:self
        name:UISceneDidActivateNotification object:nil];
    [_play release];
    [_importGame release];
    [_saves release];
    [_messageLabel release];
    [_hdText release];
    [_hdLanguage release];
    [_lighting release];
    [_showFPS release];
    [_padRumble release];
    [_displayStatus release];
    [_resolutionMode release];
    [_renderScale release];
    [_marker release];
    [_supersampling release];
    [_subtitleStyle release];
    [_renderEdge release];
    [_padGyro release];
    [_audioBlocks release];
    [_msaa release];
    [_anisotropy release];
    [_page release];
    [_navigation release];
    [_pickedPath release];
    [super dealloc];
}

- (void)startGame {
    TouchHLEDisplaySnapshot display = {0};
    int snapshot = touchhle_ios_display_capture_play(self.window, &display);
    // A display capability and a requested cap do not measure presented frames.
    UIScreen *activeScreen = self.window.screen;
    fprintf(stderr, "[DSrefresh] play display=%u maximum_hz=%ld requested_cap=%d low_power=%d resolution_mode=%u\n",
            display.display_id, (long)activeScreen.maximumFramesPerSecond,
            touchhle_ios_fps_limit_preference(), touchhle_ios_perf_low_power_mode_enabled() ? 1 : 0,
            (unsigned)touchhle_ios_resolution_mode());
    self.playRequested = YES;
    fprintf(stderr,
            "[IOSHost] launcher-play-callback overlay=%p window=%p bounds=%.0fx%.0f "
            "playFrame=%.0fx%.0f enabled=%d snapshot=%d display=%u "
            "points=%ux%u drawable=%ux%u panel=%ux%u\n",
            (__bridge void *)self, (__bridge void *)self.window,
            self.bounds.size.width, self.bounds.size.height,
            self.play.frame.size.width, self.play.frame.size.height,
            self.play.enabled ? 1 : 0, snapshot, display.display_id,
            display.point_width, display.point_height,
            display.drawable_width, display.drawable_height,
            display.panel_width, display.panel_height);
}

- (void)confirmTestSaveImport {
    UIViewController *root = self.window.rootViewController;
    if (!includedGamePresent || !self.play.enabled || !root || root.presentedViewController) return;
    UIAlertController *alert = [UIAlertController
        alertControllerWithTitle:localized(@"Import Test Saves", @"导入测试存档")
        message:localized(
            @"This switches all three story slots to completed test saves. Existing saves are copied to Test Save Backups in Files. Before continuing, back up your own saves independently, for example to iCloud Drive using Rescue Saves and Settings.",
            @"这会将三个剧情档位切换为通关测试存档。已有存档会转存到「文件」的 Test Save Backups。继续前请自行备份现有存档，例如使用「抢救存档与设置」导出到 iCloud Drive。")
        preferredStyle:UIAlertControllerStyleAlert];
    [alert addAction:[UIAlertAction actionWithTitle:localized(@"Cancel", @"取消")
        style:UIAlertActionStyleCancel handler:nil]];
    [alert addAction:[UIAlertAction actionWithTitle:localized(@"Import Three Test Slots", @"导入三档测试存档")
        style:UIAlertActionStyleDefault handler:^(UIAlertAction *action) {
            (void)action;
            self.testSavesRequested = YES;
        }]];
    [root presentViewController:alert animated:YES completion:nil];
}

- (void)setHDTextEnabled:(UISwitch *)control {
    self.subtitleStyle.enabled = control.on;
    [[NSUserDefaults standardUserDefaults] setInteger:control.on ? 7 : 0 forKey:textLayersKey];
    launcherSettingsDirty = YES;
}

- (void)setLightingEnabled:(UISwitch *)control {
    [[NSUserDefaults standardUserDefaults] setBool:control.on forKey:nativeEffectsKey];
    launcherSettingsDirty = YES;
}

- (void)padRumbleChanged:(UISwitch *)control {
    [[NSUserDefaults standardUserDefaults] setBool:control.on forKey:padRumbleKey];
}

- (void)showFPSChanged:(UISwitch *)control {
    [[NSUserDefaults standardUserDefaults] setBool:control.on forKey:showFPSKey];
    launcherSettingsDirty = YES;
}

- (void)toggleLauncherLanguage {
    [[NSUserDefaults standardUserDefaults] setObject:touchhle_ios_text_is_chinese() ? @"en" : @"zh"
                                            forKey:launcherLanguageKey];
    launcherLanguageDirty = YES;
    launcherSettingsDirty = YES;
}

- (void)layoutSubviews {
    BOOL wide = self.bounds.size.width >= 600;
    UILayoutConstraintAxis axis = wide ? UILayoutConstraintAxisHorizontal : UILayoutConstraintAxisVertical;
    if (self.page.axis != axis) self.page.axis = axis;
    if (self.navigation.axis == axis) {
        self.navigation.axis = wide ? UILayoutConstraintAxisVertical : UILayoutConstraintAxisHorizontal;
        self.navigation.distribution = wide ? UIStackViewDistributionFill : UIStackViewDistributionFillEqually;
    }
    [super layoutSubviews];
}

- (void)chooseGame {
    UIViewController *controller = self.window.rootViewController;
    if (!controller || controller.presentedViewController) return;
    self.folderAction = 0;
    // Files coordinates the import and returns a sandboxed copy to the host.
    UIDocumentPickerViewController *picker =
        [[UIDocumentPickerViewController alloc] initForOpeningContentTypes:@[UTTypeData] asCopy:YES];
    picker.delegate = self;
    picker.allowsMultipleSelection = NO;
    [controller presentViewController:picker animated:YES completion:nil];
    [picker release];
}

- (void)documentPicker:(UIDocumentPickerViewController *)controller didPickDocumentsAtURLs:(NSArray<NSURL *> *)urls {
    (void)controller;
    NSURL *url = urls.firstObject;
    int32_t action = self.folderAction;
    self.folderAction = 0;
    if (!url.isFileURL) return;
    if (action == 0) {
        self.pickedPath = url.path;
        return;
    }
    [selectedFolder release];
    selectedFolder = [url retain];
    selectedFolderAction = action;
}

- (void)documentPickerWasCancelled:(UIDocumentPickerViewController *)controller {
    (void)controller;
    self.folderAction = 0;
}

- (void)chooseFolder:(int32_t)action {
    UIViewController *root = self.window.rootViewController;
    if (!root || root.presentedViewController) return;
    self.folderAction = action;
    UIDocumentPickerViewController *picker =
        [[UIDocumentPickerViewController alloc] initForOpeningContentTypes:@[UTTypeFolder] asCopy:NO];
    picker.delegate = self;
    picker.allowsMultipleSelection = NO;
    [root presentViewController:picker animated:YES completion:nil];
    [picker release];
}
- (UIView *)hitTest:(CGPoint)point withEvent:(UIEvent *)event {
    UIView *hit = [super hitTest:point withEvent:event];
    if (landing_diagnostics_enabled()) {
        UITouch *touch = event.allTouches.anyObject;
        if (touch && touch.phase == UITouchPhaseBegan) {
            CGPoint inWindow = [self convertPoint:point toView:self.window];
            fprintf(stderr,
                    "[IOSHost] launcher-hit point=%.1f,%.1f window=%.1f,%.1f overlay=%.0fx%.0f "
                    "play=%.0fx%.0f hit=%s\n",
                    inWindow.x, inWindow.y, self.window ? self.window.bounds.size.width : 0.0,
                    self.window ? self.window.bounds.size.height : 0.0,
                    self.bounds.size.width, self.bounds.size.height,
                    self.play.frame.size.width, self.play.frame.size.height,
                    hit ? NSStringFromClass([hit class]).UTF8String : "nil");
        }
    }
    return hit == self ? nil : hit;
}
@end

static char hostOverlayKey;

UIWindow *touchhle_ios_window(SDL_Window *window) {
    SDL_SysWMinfo info;
    SDL_VERSION(&info.version);
    if (!window || !SDL_GetWindowWMInfo(window, &info) || info.subsystem != SDL_SYSWM_UIKIT)
        return nil;
    return info.info.uikit.window;
}


// A separate touch target keeps the optional FPS HUD passive. The switch is
// read once at Play. The button never holds an SDL pointer across a fold.
bool touchhle_ios_frame_dump_enabled(void) {
    return [numberPreference(frameDumpKey, @[@0, @1], 0) integerValue] == 1;
}

void touchhle_ios_frame_dump_button(SDL_Window *window, void (*request)(void), int32_t left) {
    if (![NSThread isMainThread]) return;
    UIWindow *host = touchhle_ios_window(window);
    UIView *view = host.rootViewController.view;
    if (!view || view.window != host) return;
    static char buttonKey;
    UIButton *button = objc_getAssociatedObject(view, &buttonKey);
    if (!button) {
        UIAction *tap = [UIAction actionWithHandler:^(UIAction *action) {
            (void)action;
            request();
        }];
        button = [UIButton buttonWithType:UIButtonTypeSystem];
        [button addAction:tap forControlEvents:UIControlEventTouchUpInside];
        button.accessibilityIdentifier = @"game-capture-32";
        button.accessibilityHint = localized(@"Save to Documents/FrameDumps. Capturing slows the game.",
                                             @"保存到文稿/FrameDumps。转储时游戏会变慢。");
        button.translatesAutoresizingMaskIntoConstraints = NO;
        button.backgroundColor = [UIColor colorWithWhite:0 alpha:0.72];
        button.tintColor = [UIColor whiteColor];
        button.layer.cornerRadius = 6;
        button.tag = NSIntegerMax;
        [view addSubview:button];
        [NSLayoutConstraint activateConstraints:@[
            [button.widthAnchor constraintEqualToConstant:92],
            [button.heightAnchor constraintEqualToConstant:44],
            [button.topAnchor constraintEqualToAnchor:view.safeAreaLayoutGuide.topAnchor constant:4],
            [button.trailingAnchor constraintEqualToAnchor:view.safeAreaLayoutGuide.trailingAnchor constant:-4],
        ]];
        objc_setAssociatedObject(view, &buttonKey, button, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
    }
    if (button.tag != left) {
        button.tag = left;
        button.enabled = left == 0;
        NSString *title = left < 0 ? localized(@"Failed", @"转储失败")
            : (left == 0 ? localized(@"Capture 32", @"转储 32 帧")
                         : [NSString stringWithFormat:@"%d/32", 32 - left]);
        [button setTitle:title forState:UIControlStateNormal];
    }
}

uint32_t touchhle_ios_landing_required_axis(SDL_Window *sdlWindow) {
    NSUInteger mask = touchhle_ios_host_orientation_mask(touchhle_ios_window(sdlWindow).windowScene);
    if (mask == UIInterfaceOrientationMaskLandscape) return 1;
    if (mask && !(mask & UIInterfaceOrientationMaskLandscape)) return 2;
    return 0;
}

void touchhle_ios_landing_request_orientation(SDL_Window *sdlWindow) {
    UIWindow *window = touchhle_ios_window(sdlWindow);
    UIWindowScene *scene = window.windowScene;
    if (!scene) return;
    NSUInteger mask = touchhle_ios_host_orientation_mask(scene);
    if (!mask) return;
    if (@available(iOS 16.0, *)) {
        [window.rootViewController setNeedsUpdateOfSupportedInterfaceOrientations];
        // For natural or unrestricted layouts, only refresh UIKit's mask.
        if ((mask & UIInterfaceOrientationMaskLandscape) &&
            (mask & UIInterfaceOrientationMaskPortrait)) return;
        UIInterfaceOrientation current = scene.interfaceOrientation;
#if __IPHONE_OS_VERSION_MAX_ALLOWED >= 260000
        if (@available(iOS 26.0, *)) current = scene.effectiveGeometry.interfaceOrientation;
#endif
        if (mask & (1u << current)) return;
        CGSize panel = scene.screen.nativeBounds.size;
        fprintf(stderr, "[IOSHost] orientation request mask=0x%lx current=%ld panel=%.0fx%.0f\n",
                (unsigned long)mask, (long)current, panel.width, panel.height);
        UIWindowSceneGeometryPreferencesIOS *preferences =
            [[UIWindowSceneGeometryPreferencesIOS alloc] initWithInterfaceOrientations:mask];
        [scene requestGeometryUpdateWithPreferences:preferences errorHandler:^(NSError *error) {
            fprintf(stderr, "[IOSHost] orientation request mask=0x%lx rejected: %s\n",
                    (unsigned long)mask, error.localizedDescription.UTF8String);
        }];
        [preferences release];
    } else {
        [UIViewController attemptRotationToDeviceOrientation];
    }
}

bool touchhle_ios_landing_capture_display(SDL_Window *sdlWindow, TouchHLEDisplaySnapshot *display) {
    UIWindow *window = touchhle_ios_window(sdlWindow);
    CGRect bounds = touchhle_ios_scene_bounds(window.windowScene);
    if (!window || !CGSizeEqualToSize(window.bounds.size, bounds.size)) return false;
    return touchhle_ios_display_capture_play(window, display) == 0;
}

// SDL owns the window and replaces its controller's root view when activating
// other drawables. Keep one overlay alive for the lifetime of the native window.
static TouchHLEHostOverlay *host_overlay(UIWindow *window) {
    return objc_getAssociatedObject(window, &hostOverlayKey);
}

static CGRect landing_overlay_frame(UIView *drawable) {
    CGRect frame = UIEdgeInsetsInsetRect(drawable.bounds, drawable.safeAreaInsets);
    return CGRectIsEmpty(frame) ? drawable.bounds : frame;
}

static void attach_overlay(TouchHLEHostOverlay *overlay, UIView *drawable) {
    if (!overlay || !drawable) return;
    if (overlay.superview != drawable) {
        [overlay removeFromSuperview];
        [drawable addSubview:overlay];
    }
    // The overlay starts at a zero frame and its external Auto Layout
    // constraints do not resolve when the launcher window already matches the
    // active scene size (Duo cover portrait). Drop those outer constraints and
    // set the safe-area frame directly so the native Play hit target exists.
    for (NSLayoutConstraint *constraint in drawable.constraints) {
        if (constraint.firstItem == overlay || constraint.secondItem == overlay) {
            constraint.active = NO;
        }
    }
    overlay.translatesAutoresizingMaskIntoConstraints = YES;
    overlay.frame = landing_overlay_frame(drawable);
    [overlay setNeedsLayout];
    [overlay layoutIfNeeded];
}

static TouchHLESettingsButton *settings_button(TouchHLEHostOverlay *overlay) {
    for (UIView *subview in overlay.subviews) {
        if ([subview isKindOfClass:[TouchHLESettingsButton class]])
            return (TouchHLESettingsButton *)subview;
    }
    return nil;
}

static bool landing_diagnostics_enabled(void) {
    return getenv("TOUCHHLE_IOS_LANDING_DIAGNOSE") != NULL;
}

static void landing_log_scenes(const char *phase) {
    @autoreleasepool {
        UIApplication *application = UIApplication.sharedApplication;
        UIScreen *mainScreen = UIScreen.mainScreen;
        fprintf(stderr, "[IOSHost] launcher-scenes phase=%s count=%lu mainScreen=%p\n",
                phase, (unsigned long)application.connectedScenes.count, (__bridge void *)mainScreen);
        for (UIScene *item in application.connectedScenes) {
            if (![item isKindOfClass:[UIWindowScene class]]) {
                fprintf(stderr, "[IOSHost] launcher-scenes phase=%s nonWindowScene=%p\n",
                        phase, (__bridge void *)item);
                continue;
            }
            UIWindowScene *scene = (UIWindowScene *)item;
            UIScreen *screen = scene.screen;
            CGRect native = screen ? screen.nativeBounds : CGRectZero;
            CGRect points = touchhle_ios_scene_bounds(scene);
            CGRect legacy = scene.coordinateSpace.bounds;
            fprintf(stderr,
                    "[IOSHost] launcher-scenes phase=%s scene=%p screen=%p state=%ld "
                    "interface=%ld points=%.0fx%.0f legacy=%.0fx%.0f native=%.0fx%.0f\n",
                    phase, (__bridge void *)scene, (__bridge void *)screen,
                    (long)scene.activationState, (long)scene.interfaceOrientation,
                    points.size.width, points.size.height,
                    legacy.size.width, legacy.size.height,
                    native.size.width, native.size.height);
        }
    }
}

static UIWindowScene *landing_active_scene(UIWindow *current) {
    UIApplication *application = UIApplication.sharedApplication;
    UIScreen *mainScreen = UIScreen.mainScreen;
    UIWindowScene *fallback = nil;
    UIWindowScene *currentScene = current.windowScene;

    if (currentScene && currentScene.activationState == UISceneActivationStateForegroundActive &&
        (!mainScreen || currentScene.screen == mainScreen)) {
        return currentScene;
    }
    for (UIScene *item in application.connectedScenes) {
        if (![item isKindOfClass:[UIWindowScene class]]) continue;
        UIWindowScene *scene = (UIWindowScene *)item;
        if (scene.activationState != UISceneActivationStateForegroundActive) continue;
        if (!fallback) fallback = scene;
        if (mainScreen && scene.screen == mainScreen) return scene;
    }
    if (fallback) return fallback;
    if (currentScene) return currentScene;
    for (UIWindow *window in application.windows) {
        if (window.isKeyWindow && window.windowScene) return window.windowScene;
    }
    return nil;
}

static void landing_log_window(const char *phase, UIWindow *window, UIWindowScene *active) {
    @autoreleasepool {
        if (!window) {
            fprintf(stderr, "[IOSHost] launcher-window phase=%s window=null active=%p\n",
                    phase, (__bridge void *)active);
            return;
        }
        TouchHLEHostOverlay *overlay = host_overlay(window);
        UIView *root = window.rootViewController.view;
        UIButton *play = overlay.play;
        CGRect overlayFrame = overlay ? overlay.frame : CGRectZero;
        CGRect playFrame = play ? play.frame : CGRectZero;
        CGPoint playCenter = play ? CGPointMake(CGRectGetMidX(play.bounds), CGRectGetMidY(play.bounds)) : CGPointZero;
        CGPoint playCenterInWindow = play ? [play convertPoint:playCenter toView:window] : CGPointZero;
        UIView *playHit = nil;
        if (play && play.enabled) {
            playHit = [window hitTest:playCenterInWindow withEvent:nil];
        }
        fprintf(stderr,
                "[IOSHost] launcher-window phase=%s window=%p scene=%p screen=%p activeScene=%p "
                "bounds=%.0fx%.0f root=%p overlay=%p overlayFrame=%.0fx%.0f play=%p playFrame=%.0fx%.0f "
                "playCenter=%.0f,%.0f hit=%s hidden=%d key=%d\n",
                phase, (__bridge void *)window, (__bridge void *)window.windowScene,
                (__bridge void *)window.screen, (__bridge void *)active,
                window.bounds.size.width, window.bounds.size.height,
                (__bridge void *)root, (__bridge void *)overlay,
                overlayFrame.size.width, overlayFrame.size.height,
                (__bridge void *)play, playFrame.size.width, playFrame.size.height,
                playCenterInWindow.x, playCenterInWindow.y,
                playHit ? NSStringFromClass([playHit class]).UTF8String : "nil",
                window.hidden ? 1 : 0, window.isKeyWindow ? 1 : 0);
    }
}

bool touchhle_ios_landing_sync_window(SDL_Window *sdlWindow, const char *phase) {
    @autoreleasepool {
        UIWindow *window = touchhle_ios_window(sdlWindow);
        if (!window) {
            if (landing_diagnostics_enabled()) {
                fprintf(stderr, "[IOSHost] launcher-sync phase=%s window=null\n", phase);
            }
            return false;
        }
        UIWindowScene *active = landing_active_scene(window);
        if (!active) {
            if (landing_diagnostics_enabled()) {
                fprintf(stderr, "[IOSHost] launcher-sync phase=%s no active window scene\n", phase);
            }
            return false;
        }

        // A fold can resize the same foreground scene. Sample its current
        // geometry even when the scene and UIWindow identities did not change.
        CGRect bounds = touchhle_ios_scene_bounds(active);
        if (CGRectIsEmpty(bounds)) return false;
        BOOL sceneChanged = window.windowScene != active;
        if (sceneChanged) window.windowScene = active;
        BOOL frameChanged = !CGRectEqualToRect(window.frame, bounds);
        if (frameChanged) window.frame = bounds;
        TouchHLEHostOverlay *overlay = host_overlay(window);
        if (sceneChanged || window.hidden || (!overlay && !window.isKeyWindow)) {
            [window makeKeyAndVisible];
        }
        if (sceneChanged || frameChanged) [window layoutIfNeeded];

        UIView *root = window.rootViewController.view;
        BOOL overlayChanged = root && overlay &&
            (overlay.superview != root || !CGRectEqualToRect(overlay.frame, landing_overlay_frame(root)));
        if (root && overlay && (sceneChanged || frameChanged || overlayChanged)) {
            attach_overlay(overlay, root);
        }
        if (!sceneChanged && !frameChanged && !overlayChanged) return false;

        fprintf(stderr,
                "[IOSHost] launcher-sync phase=%s window=%p scene=%p screen=%p bounds=%.0fx%.0f "
                "overlay=%p play=%p\n",
                phase, (__bridge void *)window, (__bridge void *)window.windowScene,
                (__bridge void *)window.screen, window.bounds.size.width, window.bounds.size.height,
                (__bridge void *)overlay, (__bridge void *)(overlay ? overlay.play : nil));
        landing_log_scenes(phase);
        landing_log_window(phase, window, active);
        return true;
    }
}

void touchhle_ios_landing_diagnose(SDL_Window *sdlWindow, const char *phase) {
    @autoreleasepool {
        UIWindow *window = touchhle_ios_window(sdlWindow);
        UIWindowScene *active = landing_active_scene(window);
        landing_log_scenes(phase);
        landing_log_window(phase, window, active);
    }
}

bool touchhle_ios_landing_set(SDL_Window *sdlWindow, const char *text, const char *subtitle) {
    UIWindow *window = touchhle_ios_window(sdlWindow);
    UIView *view = window.rootViewController.view;
    if (!view) return false;
    @autoreleasepool {
        TouchHLEHostOverlay *overlay = host_overlay(window);
        if (overlay && launcherLanguageDirty) {
            [overlay removeFromSuperview];
            objc_setAssociatedObject(window, &hostOverlayKey, nil, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
            overlay = nil;
        }
        launcherLanguageDirty = NO;
        if (overlay) {
            overlay.messageLabel.text = [NSString stringWithUTF8String:text];
            overlay.hdText.on = touchhle_ios_text_preferences() != 0;
            overlay.lighting.on = touchhle_ios_advanced_lighting_preference();
            overlay.showFPS.on = touchhle_ios_show_fps();
            overlay.padRumble.on = touchhle_ios_pad_rumble();
            overlay.displayStatus.text = [NSString stringWithUTF8String:subtitle];
            refreshHDLanguage(overlay.hdLanguage);
            refreshGraphicsMenus(overlay);
            UIButton *button = settings_button(overlay);
            UIButtonConfiguration *configuration = button.configuration;
            configuration.subtitle = [NSString stringWithUTF8String:subtitle];
            button.configuration = configuration;
            attach_overlay(overlay, view);
            return true;
        }
        overlay = [[TouchHLEHostOverlay alloc] initWithFrame:CGRectZero];
        [[NSNotificationCenter defaultCenter] addObserver:overlay selector:@selector(checkGraphicsGuide:)
            name:UISceneDidActivateNotification object:nil];
        overlay.translatesAutoresizingMaskIntoConstraints = NO;
        overlay.backgroundColor = launcherColor(launcherBackground);
        overlay.overrideUserInterfaceStyle = UIUserInterfaceStyleDark;

        UILabel *brand = launcherLabel(@"DeadSpaceMobile-Restored", 23, launcherText, UIFontWeightBold);
        brand.numberOfLines = 1;
        brand.adjustsFontSizeToFitWidth = YES;
        brand.minimumScaleFactor = 0.65;
        brand.accessibilityTraits |= UIAccessibilityTraitHeader;
        UILabel *label = launcherLabel([NSString stringWithUTF8String:text], 14, launcherText, UIFontWeightRegular);
        overlay.messageLabel = label;

        overlay.hdText = [[[UISwitch alloc] init] autorelease];
        overlay.hdText.accessibilityIdentifier = @"launcher-hd-text";
        overlay.hdText.on = touchhle_ios_text_preferences() != 0;
        [overlay.hdText addTarget:overlay action:@selector(setHDTextEnabled:) forControlEvents:UIControlEventValueChanged];
        UIView *textToggle = launcherSwitchRow(localized(@"HD text component (chapters / objectives / subtitles)",
            @"高清文字组件（章节 / 任务 / 字幕）"), overlay.hdText);
        overlay.hdLanguage = launcherButton(@"", @"launcher-hd-language", NO);
        overlay.hdLanguage.accessibilityLabel = localized(@"Game and HD Language", @"游戏与高清语言");
        overlay.hdLanguage.showsMenuAsPrimaryAction = YES;
        refreshHDLanguage(overlay.hdLanguage);
        __block UIButton *languageButton = overlay.hdLanguage;
        overlay.hdLanguage.menu = [UIMenu menuWithChildren:@[[UIDeferredMenuElement elementWithUncachedProvider:
            ^(void (^complete)(NSArray<UIMenuElement *> *)) {
                NSArray<NSString *> *labels = hdLanguageLabels();
                int32_t selected = gameLanguagePreference();
                UIAction *automatic = [UIAction actionWithTitle:localized(
                    @"Auto (launcher or device)", @"自动（启动器或设备语言）")
                    image:nil identifier:nil handler:^(UIAction *action) {
                        (void)action;
                        [[NSUserDefaults standardUserDefaults] removeObjectForKey:hdLanguageKey];
                        launcherSettingsDirty = YES;
                        refreshHDLanguage(languageButton);
                    }];
                automatic.state = selected < 0 ? UIMenuElementStateOn : UIMenuElementStateOff;
                NSMutableArray<UIAction *> *choices = [NSMutableArray arrayWithObject:automatic];
                for (NSUInteger i = 0; i < labels.count; i++) {
                    UIAction *choice = [UIAction actionWithTitle:labels[i] image:nil identifier:nil
                        handler:^(UIAction *action) {
                            (void)action;
                            [[NSUserDefaults standardUserDefaults] setInteger:(NSInteger)i forKey:hdLanguageKey];
                            launcherSettingsDirty = YES;
                            refreshHDLanguage(languageButton);
                        }];
                    choice.state = (int32_t)i == selected ? UIMenuElementStateOn : UIMenuElementStateOff;
                    [choices addObject:choice];
                }
                complete(choices);
            }]]];
        overlay.subtitleStyle = launcherButton(@"", @"launcher-subtitle-style", NO);
        overlay.renderEdge = launcherButton(@"", @"launcher-short-edge", NO);
        overlay.audioBlocks = launcherButton(@"", @"launcher-audio-queue", NO);
        overlay.padGyro = launcherButton(@"", @"launcher-pad-gyro", NO);
        UIStackView *quality = launcherSection(localized(@"HD Text", @"高清文字"), @[textToggle,
            overlay.subtitleStyle,
            launcherLabel(localized(@"Classic follows the original subtitle lines, timing and in-game switch.",
                                    @"仿原版沿用游戏的字幕断行、时间和字幕开关。"), 13, launcherText, UIFontWeightRegular),
            launcherLabel(localized(@"Game and HD Language", @"游戏与高清语言"), 13, launcherText, UIFontWeightMedium), overlay.hdLanguage]);
        overlay.lighting = [[[UISwitch alloc] init] autorelease];
        overlay.lighting.accessibilityIdentifier = @"launcher-advanced-lighting";
        overlay.lighting.on = touchhle_ios_advanced_lighting_preference();
        [overlay.lighting addTarget:overlay action:@selector(setLightingEnabled:) forControlEvents:UIControlEventValueChanged];
        overlay.displayStatus = launcherLabel([NSString stringWithUTF8String:subtitle], 13, launcherText, UIFontWeightRegular);
        overlay.showFPS = [[[UISwitch alloc] init] autorelease];
        overlay.showFPS.accessibilityIdentifier = @"launcher-show-fps";
        overlay.showFPS.on = touchhle_ios_show_fps();
        [overlay.showFPS addTarget:overlay action:@selector(showFPSChanged:) forControlEvents:UIControlEventValueChanged];
        overlay.resolutionMode = launcherButton(@"", @"launcher-resolution-mode", NO);
        overlay.renderScale = launcherButton(@"", @"launcher-render-scale", NO);
        UIButton *guide = launcherButton(localized(@"Graphics guide", @"查看画质说明"), @"launcher-graphics-guide", NO);
        [guide addTarget:overlay action:@selector(openGraphicsGuide) forControlEvents:UIControlEventTouchUpInside];
        overlay.marker = launcherButton(localized(@"Textures", @"纹理"), @"launcher-marker", NO);
        overlay.supersampling = launcherButton(@"", @"launcher-supersample", NO);
        overlay.msaa = launcherButton(@"", @"launcher-msaa", NO);
        overlay.anisotropy = launcherButton(@"", @"launcher-anisotropy", NO);
        refreshGraphicsMenus(overlay);
        UIStackView *display = launcherSection(localized(@"Display and Lighting", @"显示与光影"), @[
            guide, overlay.resolutionMode, overlay.renderScale, overlay.marker, overlay.renderEdge, overlay.supersampling, overlay.msaa, overlay.anisotropy,
            launcherSwitchRow(localized(@"Advanced Lighting", @"高级光影"), overlay.lighting),
            launcherSwitchRow(localized(@"Show Actual FPS", @"显示实际 FPS"), overlay.showFPS), overlay.displayStatus,
            overlay.audioBlocks,
            launcherLabel(localized(@"A shorter audio buffer can reduce delay but may cause crackling or gaps.",
                                    @"短缓冲可减少延迟，但可能产生杂音或断音。"), 13, launcherText, UIFontWeightRegular)]);
        UIStackView *data = launcherSection(localized(@"Saves and Files", @"存档与文件"), @[label]);
        NSString *credits = localized(
            @"SomJs — development, gamepad and Snapdragon Android testing\nlxyun_2 (腹黑小喵) and MisakaCharlotte (是的呀啊) — proofreading and testing\n特洛克·洛克莱斯 — verification and testing\n天雷本雷 — keyboard/mouse and Dimensity Android testing\n豆沙包里有磁 — keyboard/mouse testing with full dumps\n\nTieba Chinese Localization Team\nUpstream projects: touchHLE and HyperHLE\nThanks to the donors of the Mac and iPhone SE used for iOS development.",
            @"SomJs：项目开发、手柄及骁龙 Android 测试\nlxyun_2（腹黑小喵）、MisakaCharlotte（是的呀啊）：校对与测试\n特洛克·洛克莱斯：检查与测试\n天雷本雷：键鼠及天玑 Android 测试\n豆沙包里有磁：全转储模式键鼠测试\n\n死亡空间贴吧汉化组\n上游项目：touchHLE、HyperHLE\n感谢为 iOS 开发捐赠 Mac 和 iPhone SE 的玩家。");
        overlay.padRumble = [[[UISwitch alloc] init] autorelease];
        overlay.padRumble.accessibilityIdentifier = @"launcher-pad-rumble";
        overlay.padRumble.on = touchhle_ios_pad_rumble();
        [overlay.padRumble addTarget:overlay action:@selector(padRumbleChanged:) forControlEvents:UIControlEventValueChanged];
        UIStackView *gamepad = launcherSection(localized(@"Controller", @"手柄"), @[
            overlay.padGyro,
            launcherLabel(localized(@"Fine aiming with a supported controller. Only active while aiming.",
                                    @"仅在瞄准时用支持陀螺仪的手柄微调。"), 13, launcherText, UIFontWeightRegular),
            launcherSwitchRow(localized(@"Controller vibration", @"手柄振动"), overlay.padRumble),
            launcherLabel(localized(@"Short pulses when firing or taking damage. Requires a compatible controller.",
                                    @"开火或受伤时短暂振动。仅对支持振动的手柄生效。"), 13, launcherText, UIFontWeightRegular)]);
        UIStackView *about = launcherSection(localized(@"Authors and Credits", @"作者与鸣谢"), @[
            launcherLabel(credits, 13, launcherText, UIFontWeightRegular)]);
        UIStackView *body = [[[UIStackView alloc] initWithArrangedSubviews:@[quality, display, gamepad, data, about]] autorelease];
        body.translatesAutoresizingMaskIntoConstraints = NO;
        body.axis = UILayoutConstraintAxisVertical;
        body.spacing = 14;
        UIScrollView *scroll = [[[UIScrollView alloc] init] autorelease];
        scroll.translatesAutoresizingMaskIntoConstraints = NO;
        [scroll addSubview:body];
        overlay.navigation = [[[UIStackView alloc] initWithArrangedSubviews:@[
            launcherSectionButton(localized(@"HD Text", @"高清文字"), scroll, quality),
            launcherSectionButton(localized(@"Display", @"显示与光影"), scroll, display),
            launcherSectionButton(localized(@"Pad", @"手柄"), scroll, gamepad),
            launcherSectionButton(localized(@"Saves", @"存档与文件"), scroll, data),
            launcherSectionButton(localized(@"About", @"关于"), scroll, about),
        ]] autorelease];
        overlay.navigation.spacing = 6;
        overlay.navigation.distribution = UIStackViewDistributionFillEqually;
        [overlay.navigation setContentHuggingPriority:UILayoutPriorityRequired forAxis:UILayoutConstraintAxisHorizontal];
        UIView *spacer = [[[UIView alloc] init] autorelease];
        UIStackView *navigation = [[[UIStackView alloc] initWithArrangedSubviews:@[overlay.navigation, spacer]] autorelease];
        navigation.axis = UILayoutConstraintAxisVertical;
        overlay.page = [[[UIStackView alloc] initWithArrangedSubviews:@[navigation, scroll]] autorelease];
        overlay.page.translatesAutoresizingMaskIntoConstraints = NO;
        overlay.page.spacing = 10;
        UIButton *language = launcherButton(touchhle_ios_text_is_chinese() ? @"English" : @"中文", @"launcher-language", NO);
        [language addTarget:overlay action:@selector(toggleLauncherLanguage) forControlEvents:UIControlEventPrimaryActionTriggered];
        UIStackView *header = [[[UIStackView alloc] initWithArrangedSubviews:@[brand, language]] autorelease];
        header.translatesAutoresizingMaskIntoConstraints = NO;
        header.alignment = UIStackViewAlignmentCenter;
        header.spacing = 8;

        TouchHLESettingsButton *button = [[TouchHLESettingsButton alloc] initWithFrame:CGRectZero];
        button.translatesAutoresizingMaskIntoConstraints = NO;
        UIButtonConfiguration *configuration = [UIButtonConfiguration plainButtonConfiguration];
        configuration.title = localized(@"Host Settings", @"宿主设置");
        configuration.subtitle = [NSString stringWithUTF8String:subtitle];
        configuration.baseForegroundColor = launcherColor(launcherAccent);
        button.configuration = configuration;
        button.accessibilityIdentifier = @"host-settings-button";
        button.accessibilityHint = localized(@"Opens this app's page in iOS Settings", @"打开此应用的系统设置");
        [button addTarget:button action:@selector(openHostSettings)
            forControlEvents:UIControlEventPrimaryActionTriggered];

        overlay.play = launcherButton(localized(@"Play", @"启动游戏"), @"launcher-play", YES);
        overlay.importGame = launcherButton(localized(@"Import", @"导入"), @"launcher-import", NO);
        [overlay.play addTarget:overlay action:@selector(startGame)
            forControlEvents:UIControlEventPrimaryActionTriggered];
        [overlay.importGame addTarget:overlay action:@selector(chooseGame)
            forControlEvents:UIControlEventPrimaryActionTriggered];
        overlay.saves = launcherButton(localized(@"Saves", @"存档"), @"launcher-saves", NO);
        overlay.saves.showsMenuAsPrimaryAction = YES;
        NSMutableArray<UIAction *> *slots = [NSMutableArray arrayWithCapacity:4];
        for (int32_t slot = 0; slot < 3; slot++) {
            [slots addObject:[UIAction actionWithTitle:[NSString stringWithFormat:localized(@"Story Slot %d", @"剧情存档 %d"), slot + 1]
                image:nil identifier:nil handler:^(UIAction *action) {
                    (void)action;
                    saveSlotRequest = slot;
                }]];
        }
        [slots addObject:[UIAction actionWithTitle:localized(@"Shared Settings and Modules", @"共享设置与内购模块")
            image:nil identifier:nil handler:^(UIAction *action) { (void)action; saveSlotRequest = 3; }]];
        UIMenu *editor = [UIMenu menuWithTitle:localized(@"Save Editor", @"存档编辑器") children:slots];
        NSArray<NSString *> *folderLabels = @[
            localized(@"Export Game and Saves", @"导出游戏与存档"),
            localized(@"Export Game, Saves and HD Textures", @"导出游戏、存档和高清纹理"),
            localized(@"Rescue Saves and Settings", @"抢救存档与设置"),
            localized(@"Restore Data Folder", @"恢复游戏资料夹"),
        ];
        // Under manual retain/release, a __block reference does not retain the
        // view through the menu that it owns.
        __block TouchHLEHostOverlay *owner = overlay;
        NSMutableArray<UIAction *> *folderItems = [NSMutableArray arrayWithCapacity:4];
        for (NSUInteger i = 0; i < folderLabels.count; i++) {
            int32_t action = (int32_t)i + 1;
            [folderItems addObject:[UIAction actionWithTitle:folderLabels[i] image:nil identifier:nil
                handler:^(UIAction *item) {
                    (void)item;
                    if (action == 4) {
                        [owner chooseFolder:action];
                        return;
                    }
                    UIViewController *root = owner.window.rootViewController;
                    if (!root || root.presentedViewController) return;
                    UIAlertController *hint = [UIAlertController
                        alertControllerWithTitle:folderLabels[i]
                        message:localized(@"Choose iCloud Drive or another Files provider outside this app.",
                            @"请选择 iCloud Drive 或其他独立于本应用的文件位置。")
                        preferredStyle:UIAlertControllerStyleAlert];
                    [hint addAction:[UIAlertAction actionWithTitle:localized(@"Cancel", @"取消") style:UIAlertActionStyleCancel handler:nil]];
                    [hint addAction:[UIAlertAction actionWithTitle:localized(@"Choose Folder", @"选择文件夹") style:UIAlertActionStyleDefault
                        handler:^(UIAlertAction *confirm) {
                            (void)confirm;
                            TouchHLEHostOverlay *activeOverlay = owner;
                            dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 350 * NSEC_PER_MSEC),
                                dispatch_get_main_queue(), ^{ [activeOverlay chooseFolder:action]; });
                        }]];
                    [root presentViewController:hint animated:YES completion:nil];
                }]];
        }
        UIMenu *portability = [UIMenu menuWithTitle:localized(@"Data Folder", @"游戏资料夹") children:folderItems];
        overlay.saves.menu = [UIMenu menuWithChildren:@[editor, portability]];
        UIButton *options = launcherButton(localized(@"Options", @"选项"), @"launcher-options", NO);
        options.showsMenuAsPrimaryAction = YES;
        options.menu = [UIMenu menuWithChildren:@[
            [UIDeferredMenuElement elementWithUncachedProvider:^(void (^complete)(NSArray<UIMenuElement *> *)) {
                NSMutableArray<UIMenuElement *> *items = [NSMutableArray arrayWithArray:@[
                    numberMenu(localized(@"Frame Rate", @"帧率"), @"DSHostFrameRateLimit",
                        @[localized(@"Unlimited", @"无上限"), localized(@"Game Options", @"游戏设置"), @"30 FPS", @"60 FPS", @"70 FPS", @"90 FPS", @"120 FPS"],
                        @[@(-1), @0, @30, @60, @70, @90, @120], 60),
                    numberMenu(localized(@"Texture Tier on Import", @"导入纹理档位"), textureTierKey,
                        @[localized(@"Original", @"原版"), @"2×", @"4×"], textureTiers(), 2),
                ]];
                UIAction *followDevice = [UIAction actionWithTitle:localized(
                    @"Use Device Language for Launcher", @"启动器跟随设备语言")
                    image:nil identifier:nil handler:^(UIAction *action) {
                        (void)action;
                        [[NSUserDefaults standardUserDefaults] removeObjectForKey:launcherLanguageKey];
                        launcherLanguageDirty = YES;
                        launcherSettingsDirty = YES;
                    }];
                followDevice.state = launcherLanguageOverride() ? UIMenuElementStateOff : UIMenuElementStateOn;
                [items addObject:followDevice];
                if (includedGamePresent && localGamePresent) {
                    UIAction *included = [UIAction actionWithTitle:localized(@"Use Included Game", @"使用内置游戏") image:nil identifier:nil
                        handler:^(UIAction *action) { (void)action; gameSourceRequest = 1; }];
                    UIAction *local = [UIAction actionWithTitle:localized(@"Use Local Game", @"使用本地游戏") image:nil identifier:nil
                        handler:^(UIAction *action) { (void)action; gameSourceRequest = 2; }];
                    [items addObject:[UIMenu menuWithTitle:localized(@"Game Data", @"游戏资料") children:@[included, local]]];
                }
                NSMutableArray<UIMenuElement *> *debug = [NSMutableArray arrayWithObject:
                    numberMenu(localized(@"Screen Orientation", @"屏幕方向"), orientationModeKey,
                        @[localized(@"Landscape Only", @"仅横屏"),
                          localized(@"Portrait Only", @"仅竖屏"),
                          localized(@"Allow Rotation", @"不限制旋转")], @[@0, @1, @2], 0)];
                if (frameDumpAvailable) {
                    [debug addObject:numberMenu(localized(@"Frame Dump", @"帧转储"), frameDumpKey,
                        @[localized(@"Off", @"关闭"),
                          localized(@"Show Capture 32 · capture slows gameplay", @"局内显示转储 32 帧按钮 · 录制时会变慢")],
                        @[@0, @1], 0)];
                }
                if (includedGamePresent) {
                    UIAction *testSaves = [UIAction actionWithTitle:localized(@"Import Test Saves", @"导入测试存档")
                        image:nil identifier:@"launcher-import-test-saves" handler:^(UIAction *action) {
                            (void)action;
                            [owner confirmTestSaveImport];
                        }];
                    [debug addObject:testSaves];
                }
                [items addObject:[UIMenu menuWithTitle:localized(@"Debug", @"调试") children:debug]];
                complete(items);
            }]
        ]];
        UIStackView *actions = [[UIStackView alloc]
            initWithArrangedSubviews:@[overlay.play, overlay.importGame, options, overlay.saves]];
        actions.translatesAutoresizingMaskIntoConstraints = NO;
        actions.axis = UILayoutConstraintAxisHorizontal;
        actions.distribution = UIStackViewDistributionFillEqually;
        actions.spacing = 8;
        [overlay addSubview:header];
        [overlay addSubview:overlay.page];
        [overlay addSubview:actions];
        [overlay addSubview:button];
        [NSLayoutConstraint activateConstraints:@[
            [header.leadingAnchor constraintEqualToAnchor:overlay.leadingAnchor constant:16],
            [header.trailingAnchor constraintEqualToAnchor:overlay.trailingAnchor constant:-16],
            [header.topAnchor constraintEqualToAnchor:overlay.topAnchor constant:8],
            [overlay.page.leadingAnchor constraintEqualToAnchor:header.leadingAnchor],
            [overlay.page.trailingAnchor constraintEqualToAnchor:header.trailingAnchor],
            [overlay.page.topAnchor constraintEqualToAnchor:header.bottomAnchor constant:8],
            [overlay.page.bottomAnchor constraintEqualToAnchor:actions.topAnchor constant:-8],
            [body.leadingAnchor constraintEqualToAnchor:scroll.contentLayoutGuide.leadingAnchor],
            [body.trailingAnchor constraintEqualToAnchor:scroll.contentLayoutGuide.trailingAnchor],
            [body.topAnchor constraintEqualToAnchor:scroll.contentLayoutGuide.topAnchor],
            [body.bottomAnchor constraintEqualToAnchor:scroll.contentLayoutGuide.bottomAnchor],
            [body.widthAnchor constraintEqualToAnchor:scroll.frameLayoutGuide.widthAnchor],
            [actions.leadingAnchor constraintEqualToAnchor:overlay.leadingAnchor constant:16],
            [actions.trailingAnchor constraintEqualToAnchor:overlay.trailingAnchor constant:-16],
            [actions.bottomAnchor constraintEqualToAnchor:button.topAnchor constant:-8],
            [button.centerXAnchor constraintEqualToAnchor:overlay.centerXAnchor],
            [button.leadingAnchor constraintGreaterThanOrEqualToAnchor:overlay.leadingAnchor constant:16],
            [button.trailingAnchor constraintLessThanOrEqualToAnchor:overlay.trailingAnchor constant:-16],
            [button.bottomAnchor constraintEqualToAnchor:overlay.bottomAnchor constant:-12],
            [button.heightAnchor constraintGreaterThanOrEqualToConstant:44],
        ]];
        objc_setAssociatedObject(window, &hostOverlayKey, overlay, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
        attach_overlay(overlay, view);
        [overlay release];
        [actions release];
        [button release];
    }
    return true;
}

void touchhle_ios_landing_controls(SDL_Window *window, bool ready, bool importing) {
    TouchHLEHostOverlay *overlay = host_overlay(touchhle_ios_window(window));
    if (!importing) [overlay checkGraphicsGuide:nil];
    overlay.play.enabled = ready && !importing;
    overlay.importGame.enabled = !importing;
    overlay.saves.enabled = !importing;
}

bool touchhle_ios_landing_take_path(SDL_Window *window, char *path, size_t capacity) {
    TouchHLEHostOverlay *overlay = host_overlay(touchhle_ios_window(window));
    const char *value = overlay.pickedPath.fileSystemRepresentation;
    if (!value) return false;
    size_t bytes = strlen(value) + 1;
    if (bytes > capacity) return false;
    memcpy(path, value, bytes);
    overlay.pickedPath = nil;
    return true;
}

bool touchhle_ios_landing_take_play(SDL_Window *window) {
    TouchHLEHostOverlay *overlay = host_overlay(touchhle_ios_window(window));
    BOOL requested = overlay.playRequested;
    overlay.playRequested = NO;
    if (requested) {
        fprintf(stderr,
                "[IOSHost] launcher-play-intent window=%p overlay=%p overlayFrame=%.0fx%.0f "
                "playFrame=%.0fx%.0f\n",
                (__bridge void *)touchhle_ios_window(window), (__bridge void *)overlay,
                overlay ? overlay.frame.size.width : 0.0,
                overlay ? overlay.frame.size.height : 0.0,
                overlay ? overlay.play.frame.size.width : 0.0,
                overlay ? overlay.play.frame.size.height : 0.0);
    }
    return requested;
}

void touchhle_ios_marker_menu(SDL_Window *window, int32_t mask, int32_t selected, bool busy) {
    TouchHLEHostOverlay *overlay = host_overlay(touchhle_ios_window(window));
    UIButton *button = overlay.marker;
    button.hidden = mask < 0;
    button.enabled = !busy;
    if (mask < 0 || busy) return;
    NSMutableArray<UIMenuElement *> *items = [NSMutableArray array];
    for (NSNumber *level in textureTiers()) {
        int32_t n = level.intValue;
        if (n != 0 && !(mask & (1 << n))) continue;
        NSString *title = n == 0 ? localized(@"Original", @"原版") :
            [NSString stringWithFormat:@"vandal.marker · %d×", n];
        UIAction *item = [UIAction actionWithTitle:title image:nil identifier:nil handler:^(UIAction *action) {
            (void)action; gameSourceRequest = 10 + n;
        }];
        item.state = n == selected ? UIMenuElementStateOn : UIMenuElementStateOff;
        [items addObject:item];
    }
    [items addObject:[UIAction actionWithTitle:localized(@"Import vandal.marker…", @"导入 vandal.marker…")
        image:nil identifier:nil handler:^(UIAction *action) {
            (void)action; [host_overlay(touchhle_ios_window(window)) chooseGame];
        }]];
    NSString *quality = selected ? [NSString stringWithFormat:@"%d×", selected] : localized(@"Original", @"原版");
    UIButtonConfiguration *cfg = button.configuration;
    cfg.title = [NSString stringWithFormat:@"%@ · %@", localized(@"Textures", @"纹理"), quality];
    button.configuration = cfg;
    button.showsMenuAsPrimaryAction = YES;
    button.menu = [UIMenu menuWithTitle:localized(@"Included game · Texture pack", @"内置游戏 · 纹理包") children:items];
}

void touchhle_ios_landing_sources(bool included, bool local) {
    includedGamePresent = included;
    localGamePresent = local;
}

bool touchhle_ios_landing_take_test_saves(SDL_Window *window) {
    TouchHLEHostOverlay *overlay = host_overlay(touchhle_ios_window(window));
    BOOL requested = overlay.testSavesRequested;
    overlay.testSavesRequested = NO;
    return requested;
}

int32_t touchhle_ios_landing_take_source(void) {
    int32_t request = gameSourceRequest;
    gameSourceRequest = 0;
    return request;
}

bool touchhle_ios_landing_take_settings(void) {
    BOOL dirty = launcherSettingsDirty;
    launcherSettingsDirty = NO;
    return dirty;
}

int32_t touchhle_ios_landing_tier(void) {
    return numberPreference(textureTierKey, textureTiers(), 2).intValue;
}

int32_t touchhle_ios_landing_take_save_slot(void) {
    int32_t request = saveSlotRequest;
    saveSlotRequest = -1;
    return request;
}

@interface TouchHLESaveEditor : UITableViewController
@property(nonatomic) uint32_t slot;
@property(nonatomic, retain) NSDictionary<NSString *, NSString *> *values;
@property(nonatomic, retain) NSMutableDictionary<NSString *, NSString *> *changes;
@property(nonatomic, retain) NSArray<NSArray<NSString *> *> *groups;
@property(nonatomic, retain) NSArray<NSString *> *titles;
@end

static NSString *saveFieldTitle(NSString *path) {
    NSDictionary *common = @{
        @"player/inventory/credits":localized(@"Credits", @"信用点"),
        @"player/inventory/nodes":localized(@"Power Nodes", @"能量节点"),
        @"player/upgrade_level_rig":localized(@"RIG Level", @"护甲等级"),
        @"player/hp":localized(@"Health", @"生命值"),
        @"player/upgrade_level_health":localized(@"Health Upgrade", @"生命升级"),
        @"player/upgrade_level_o2":localized(@"Oxygen Upgrade", @"氧气升级"),
        @"player/weapons/burst_rifle/available":localized(@"Heavy Pulse Rifle — Owned", @"大脉冲 — 持有"),
        @"player/weapons/burst_rifle/clip":localized(@"Heavy Pulse Rifle — Clip", @"大脉冲 — 弹匣"),
        @"player/weapons/burst_rifle/altmode":localized(@"Heavy Pulse Rifle — Alt Mode", @"大脉冲 — 副模式"),
        @"dlc_modules/attack/unlocked":localized(@"Damage Module", @"伤害模块"),
        @"dlc_modules/defense/unlocked":localized(@"Armor Module", @"护甲模块"),
        @"dlc_modules/loot/unlocked":localized(@"Credit Module", @"信用点模块"),
        @"auto_reload":localized(@"Auto reload", @"自动装填"),
        @"brightness":localized(@"Brightness", @"亮度"),
        @"music_volume":localized(@"Music volume", @"音乐音量"),
        @"sensitivity":localized(@"Sensitivity", @"灵敏度"),
        @"sfx_volume":localized(@"Sound effects volume", @"音效音量"),
        @"subtitles_enabled":localized(@"Subtitles", @"字幕"),
        @"tutorials_enabled":localized(@"Tutorials", @"教程提示"),
        @"y_flipped":localized(@"Invert vertical look", @"反转垂直视角"),
    };
    return common[path] ?: path;
}

@implementation TouchHLESaveEditor
- (void)dealloc {
    [_values release];
    [_changes release];
    [_groups release];
    [_titles release];
    [super dealloc];
}

- (void)viewDidLoad {
    [super viewDidLoad];
    self.overrideUserInterfaceStyle = UIUserInterfaceStyleDark;
    self.navigationItem.leftBarButtonItem = [[[UIBarButtonItem alloc] initWithBarButtonSystemItem:UIBarButtonSystemItemCancel
        target:self action:@selector(cancel)] autorelease];
    self.navigationItem.rightBarButtonItem = [[[UIBarButtonItem alloc] initWithBarButtonSystemItem:UIBarButtonSystemItemSave
        target:self action:@selector(save)] autorelease];
    self.navigationItem.rightBarButtonItem.enabled = NO;
    self.changes = [NSMutableDictionary dictionary];
    NSArray<NSString *> *quick = self.slot == 3
        ? @[@"dlc_modules/attack/unlocked", @"dlc_modules/defense/unlocked", @"dlc_modules/loot/unlocked"]
        : @[@"player/inventory/credits", @"player/inventory/nodes", @"player/upgrade_level_rig",
        @"player/weapons/burst_rifle/available", @"player/weapons/burst_rifle/clip", @"player/weapons/burst_rifle/altmode"];
    NSArray<NSMutableArray<NSString *> *> *sections = @[[NSMutableArray array], [NSMutableArray array], [NSMutableArray array], [NSMutableArray array]];
    for (NSString *key in quick) {
        if (self.values[key]) [sections[0] addObject:key];
    }
    for (NSString *key in [self.values.allKeys sortedArrayUsingSelector:@selector(compare:)]) {
        if ([quick containsObject:key]) continue;
        NSUInteger category = [key hasPrefix:@"player/weapons/"] ? 1 : [key hasPrefix:@"player/"] ? 2 : 3;
        [sections[category] addObject:key];
    }
    if (self.slot == 3) {
        self.groups = @[sections[0], sections[3]];
        self.titles = @[localized(@"Bonus modules · All three slots", @"内购模块 · 三档共享"),
                        localized(@"Shared Settings", @"共享设置")];
    } else {
        self.groups = sections;
        self.titles = @[localized(@"Quick Edit", @"快捷修改"), localized(@"Weapons", @"武器"),
            localized(@"Player", @"角色"), localized(@"Progress and Settings", @"进度与设置")];
    }
    self.tableView.keyboardDismissMode = UIScrollViewKeyboardDismissModeOnDrag;
    self.tableView.rowHeight = UITableViewAutomaticDimension;
    self.tableView.estimatedRowHeight = 60;
}

- (void)cancel { [self dismissViewControllerAnimated:YES completion:nil]; }

- (void)save {
    NSData *data = [NSJSONSerialization dataWithJSONObject:self.changes options:0 error:NULL];
    if (!data || data.length >= 64 * 1024) return;
    [saveChangeJSON release];
    saveChangeJSON = [data retain];
    saveChangeSlot = self.slot;
    [self dismissViewControllerAnimated:YES completion:nil];
}

- (NSInteger)numberOfSectionsInTableView:(UITableView *)tableView {
    (void)tableView;
    return (NSInteger)self.groups.count;
}

- (NSInteger)tableView:(UITableView *)tableView numberOfRowsInSection:(NSInteger)section {
    (void)tableView;
    return (NSInteger)self.groups[(NSUInteger)section].count;
}

- (NSString *)tableView:(UITableView *)tableView titleForHeaderInSection:(NSInteger)section {
    (void)tableView;
    return self.groups[(NSUInteger)section].count ? self.titles[(NSUInteger)section] : nil;
}

- (NSString *)tableView:(UITableView *)tableView titleForFooterInSection:(NSInteger)section {
    (void)tableView;
    if (self.slot == 3 && section == 0) {
        return localized(@"Save, then load a slot to apply the changes. Switching a module off removes its bonus and RIG attachment. Credits already collected are kept. Editing is local and makes no purchase.",
            @"保存后重新读档生效。关闭会移除对应加成和背甲上的模块，已拾取的信用点保留。只修改本地存档，不会发起购买。");
    }
    return (NSUInteger)section + 1 == self.groups.count
        ? localized(@"Saving backs up all three slots. Use Data Folder to export an external copy.",
                    @"保存时会备份三个存档槽。可用游戏资料夹导出外部备份。") : nil;
}

- (UITableViewCell *)tableView:(UITableView *)tableView cellForRowAtIndexPath:(NSIndexPath *)indexPath {
    BOOL module = self.slot == 3 && indexPath.section == 0;
    NSString *reuse = module ? @"module" : @"scalar";
    UITableViewCell *cell = [tableView dequeueReusableCellWithIdentifier:reuse];
    if (!cell) cell = [[[UITableViewCell alloc] initWithStyle:UITableViewCellStyleSubtitle reuseIdentifier:reuse] autorelease];
    NSString *key = self.groups[(NSUInteger)indexPath.section][(NSUInteger)indexPath.row];
    cell.textLabel.text = saveFieldTitle(key);
    cell.textLabel.numberOfLines = 2;
    if (module) {
        NSDictionary *details = @{
            @"dlc_modules/attack/unlocked":localized(@"+25% damage to Necromorphs", @"对尸变体造成的伤害 +25%"),
            @"dlc_modules/defense/unlocked":localized(@"−25% damage taken", @"受到的伤害 −25%"),
            @"dlc_modules/loot/unlocked":localized(@"+25% credits per pickup", @"拾取的信用点 +25%"),
        };
        cell.detailTextLabel.text = details[key];
        cell.detailTextLabel.numberOfLines = 0;
        cell.selectionStyle = UITableViewCellSelectionStyleNone;
        UISwitch *toggle = (UISwitch *)cell.accessoryView;
        if (!toggle) {
            toggle = [[[UISwitch alloc] initWithFrame:CGRectZero] autorelease];
            [toggle addTarget:self action:@selector(moduleChanged:) forControlEvents:UIControlEventValueChanged];
            cell.accessoryView = toggle;
        }
        toggle.tag = indexPath.row;
        toggle.accessibilityIdentifier = [@"dlc-" stringByAppendingString:[key componentsSeparatedByString:@"/"][1]];
        toggle.accessibilityLabel = cell.textLabel.text;
        toggle.accessibilityHint = cell.detailTextLabel.text;
        toggle.on = [(self.changes[key] ?: self.values[key]) boolValue];
        return cell;
    }
    cell.detailTextLabel.text = self.changes[key] ?: self.values[key];
    cell.accessoryType = UITableViewCellAccessoryDisclosureIndicator;
    return cell;
}

- (void)moduleChanged:(UISwitch *)toggle {
    NSString *key = self.groups[0][(NSUInteger)toggle.tag];
    if (toggle.isOn == [self.values[key] boolValue]) [self.changes removeObjectForKey:key];
    else self.changes[key] = toggle.isOn ? @"1" : @"0";
    self.navigationItem.rightBarButtonItem.enabled = self.changes.count != 0;
}

- (void)tableView:(UITableView *)tableView didSelectRowAtIndexPath:(NSIndexPath *)indexPath {
    [tableView deselectRowAtIndexPath:indexPath animated:YES];
    if (self.slot == 3 && indexPath.section == 0) return;
    NSString *key = self.groups[(NSUInteger)indexPath.section][(NSUInteger)indexPath.row];
    UIAlertController *editor = [UIAlertController alertControllerWithTitle:saveFieldTitle(key)
        message:key preferredStyle:UIAlertControllerStyleAlert];
    [editor addTextFieldWithConfigurationHandler:^(UITextField *box) {
        box.accessibilityIdentifier = @"save-field-value";
        box.keyboardType = UIKeyboardTypeDecimalPad;
        box.text = self.changes[key] ?: self.values[key];
    }];
    [editor addAction:[UIAlertAction actionWithTitle:localized(@"Cancel", @"取消") style:UIAlertActionStyleCancel handler:nil]];
    __block UIAlertController *entry = editor;
    [editor addAction:[UIAlertAction actionWithTitle:localized(@"Apply", @"应用") style:UIAlertActionStyleDefault
        handler:^(UIAlertAction *action) {
            (void)action;
            NSString *value = [entry.textFields.firstObject.text stringByTrimmingCharactersInSet:
                NSCharacterSet.whitespaceAndNewlineCharacterSet];
            value = [value stringByReplacingOccurrencesOfString:@"," withString:@"."];
            if (!value.length) return;
            if ([value isEqualToString:self.values[key]]) [self.changes removeObjectForKey:key];
            else self.changes[key] = value;
            self.navigationItem.rightBarButtonItem.enabled = self.changes.count != 0;
            [self.tableView reloadRowsAtIndexPaths:@[indexPath] withRowAnimation:UITableViewRowAnimationNone];
        }]];
    [self presentViewController:editor animated:YES completion:nil];
}
@end

bool touchhle_ios_landing_take_save_change(uint32_t *slot, char *json, size_t capacity) {
    if (!saveChangeJSON || saveChangeJSON.length >= capacity) return false;
    *slot = saveChangeSlot;
    memcpy(json, saveChangeJSON.bytes, saveChangeJSON.length);
    json[saveChangeJSON.length] = '\0';
    [saveChangeJSON release];
    saveChangeJSON = nil;
    return true;
}

void touchhle_ios_landing_show_save(SDL_Window *window, uint32_t slot, const char *json) {
    UIViewController *root = touchhle_ios_window(window).rootViewController;
    if (!root || root.presentedViewController) return;
    NSData *data = [NSData dataWithBytes:json length:strlen(json)];
    NSDictionary *fields = [NSJSONSerialization JSONObjectWithData:data options:0 error:NULL];
    if (![fields isKindOfClass:NSDictionary.class] || fields.count == 0) return;
    TouchHLESaveEditor *editor = [[[TouchHLESaveEditor alloc] initWithStyle:UITableViewStyleInsetGrouped] autorelease];
    editor.slot = slot;
    editor.values = fields;
    editor.title = slot == 3 ? localized(@"Shared Settings and Modules", @"共享设置与内购模块")
        : [NSString stringWithFormat:localized(@"Story Slot %u", @"剧情存档 %u"), slot + 1];
    UINavigationController *navigation = [[[UINavigationController alloc] initWithRootViewController:editor] autorelease];
    navigation.overrideUserInterfaceStyle = UIUserInterfaceStyleDark;
    [root presentViewController:navigation animated:YES completion:nil];
}


bool touchhle_ios_take_folder(int32_t *action, void **handle) {
    if (!selectedFolder) return false;
    *action = selectedFolderAction;
    *handle = selectedFolder;
    selectedFolder = nil;
    selectedFolderAction = 0;
    return true;
}

int32_t touchhle_ios_coordinate_folder(void *handle, bool writing, void *context,
                                       TouchHLEFolderAccess access) {
    @autoreleasepool {
        NSURL *folder = (NSURL *)handle;
        if (![folder startAccessingSecurityScopedResource]) {
            [folder release];
            return 1;
        }
        NSString *home = [NSURL fileURLWithPath:NSHomeDirectory()].URLByResolvingSymlinksInPath.path;
        NSString *path = folder.URLByResolvingSymlinksInPath.path;
        if (writing && home && ([path isEqualToString:home]
            || [path hasPrefix:[home stringByAppendingString:@"/"]])) {
            [folder stopAccessingSecurityScopedResource];
            [folder release];
            return 2;
        }
        NSFileCoordinator *coordinator = [[[NSFileCoordinator alloc] initWithFilePresenter:nil] autorelease];
        NSError *error = nil;
        __block bool completed = false;
        void (^useFolder)(NSURL *) = ^(NSURL *url) {
            const char *nativePath = url.fileSystemRepresentation;
            if (nativePath) completed = access(nativePath, context);
        };
        if (writing) {
            [coordinator coordinateWritingItemAtURL:folder options:0 error:&error byAccessor:useFolder];
        } else {
            [coordinator coordinateReadingItemAtURL:folder options:0 error:&error byAccessor:useFolder];
        }
        [folder stopAccessingSecurityScopedResource];
        [folder release];
        return completed ? 0 : 3;
    }
}

void touchhle_ios_get_portable_preferences(TouchHLEPortablePreferences *out) {
    NSUserDefaults *defaults = [NSUserDefaults standardUserDefaults];
    NSInteger fps = touchhle_ios_fps_limit_preference();
    int32_t tier = touchhle_ios_landing_tier();
    out->fps = (fps == -1 || fps == 30 || fps == 60 || fps == 70 || fps == 90 || fps == 120) ? (int32_t)fps : 0;
    out->tier = tier;
    out->text_layers = touchhle_ios_text_preferences();
    out->advanced_lighting = touchhle_ios_advanced_lighting_preference() ? 1 : 0;
    // Do not freeze the source phone's automatic choice in a portable backup.
    out->hd_language = (uint32_t)gameLanguagePreference();
    out->show_fps = touchhle_ios_show_fps() ? 1 : 0;
    out->resolution_mode = touchhle_ios_resolution_mode();
    out->render_scale = touchhle_ios_render_scale();
    out->supersample = touchhle_ios_supersample();
    out->msaa_samples = touchhle_ios_msaa_samples();
    out->anisotropy = touchhle_ios_anisotropy();
}

bool touchhle_ios_set_portable_preferences(const TouchHLEPortablePreferences *values) {
    NSUserDefaults *defaults = [NSUserDefaults standardUserDefaults];
    [defaults setInteger:values->fps forKey:@"DSHostFrameRateLimit"];
    [defaults setInteger:values->tier == 6 ? 4 : values->tier forKey:textureTierKey];
    [defaults setInteger:values->text_layers forKey:textLayersKey];
    [defaults setInteger:values->advanced_lighting forKey:nativeEffectsKey];
    if (values->hd_language == UINT32_MAX)
        [defaults removeObjectForKey:hdLanguageKey];
    else if (values->hd_language < 8)
        [defaults setInteger:values->hd_language forKey:hdLanguageKey];
    // Older exports without a language leave the local choice untouched.
    [defaults setBool:values->show_fps != 0 forKey:showFPSKey];
    [defaults setInteger:values->resolution_mode forKey:resolutionModeKey];
    [defaults setInteger:values->render_scale forKey:renderScaleKey];
    [defaults setInteger:values->supersample forKey:supersampleKey];
    [defaults setInteger:values->msaa_samples forKey:msaaKey];
    [defaults setInteger:values->anisotropy forKey:anisoKey];
    // The pending portable preset is cleared from the generation only after
    // the launcher has written these values.
    return [defaults synchronize];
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
        UIWindow *nativeWindow = touchhle_ios_window(window);
        if (!nativeWindow)
            return SDL_SetError("Current GL view requires its UIKit SDL window");
        if (!view || ![view respondsToSelector:@selector(setSDLWindow:)])
            return SDL_SetError("Current UIKit drawable is not an SDL window view");
        if (nativeWindow.rootViewController.view == view)
            return 0;
        // Keep the offscreen view alive while SDL removes/reinserts its owner.
        [view retain];
        [(id<TouchHLESDLWindowView>)view setSDLWindow:NULL];
        [(id<TouchHLESDLWindowView>)view setSDLWindow:window];
        [view release];
        if (nativeWindow.rootViewController.view != view)
            return SDL_SetError("SDL failed to restore the current GL drawable view");
        attach_overlay(host_overlay(nativeWindow), view);
        fprintf(stderr, "[IOSHost] restored active SDL GL view before window presentation\n");
        return 0;
    }
}

#if TARGET_OS_SIMULATOR
static bool overlay_matches_drawable(UIWindow *window, UIView *drawable,
                                     TouchHLEHostOverlay *overlay, UIButton *button) {
    if (window.rootViewController.view != drawable
        || host_overlay(window) != overlay || overlay.superview != drawable
        || settings_button(overlay) != button) {
        fprintf(stderr, "[IOSHost] simulator overlay attachment or identity mismatch\n");
        return false;
    }
    [window layoutIfNeeded];
    UIView *row = overlay.play.superview;
    if (![row isKindOfClass:UIStackView.class] || row.superview != overlay
        || ((UIStackView *)row).arrangedSubviews.count != 4
        || overlay.importGame.superview != row || overlay.saves.superview != row
        || overlay.play.enabled || !overlay.importGame.enabled || !overlay.saves.enabled) {
        fprintf(stderr, "[IOSHost] simulator launcher controls or empty-resource gate mismatch\n");
        return false;
    }
    CGRect safe = drawable.safeAreaLayoutGuide.layoutFrame;
    if (CGRectIsEmpty(safe) || CGRectIsEmpty(overlay.frame)
        || !CGRectContainsRect(CGRectInset(safe, -0.5, -0.5), overlay.frame)
        || !CGRectContainsRect(CGRectInset(overlay.frame, -0.5, -0.5), safe)
        || CGRectGetHeight(button.frame) < 44
        || !CGRectContainsRect(overlay.bounds, button.frame)) {
        fprintf(stderr, "[IOSHost] simulator overlay safe area or button geometry mismatch\n");
        return false;
    }

    CGPoint center = [overlay convertPoint:button.center toView:drawable];
    CGPoint empty = [overlay convertPoint:CGPointMake(1, 1) toView:drawable];
    UIView *hit = [drawable hitTest:center withEvent:nil];
    if (!(hit == button || [hit isDescendantOfView:button])
        || [drawable hitTest:empty withEvent:nil] != drawable) {
        fprintf(stderr, "[IOSHost] simulator system settings or pass-through hit mismatch\n");
        return false;
    }
    NSArray<NSString *> *ids = @[@"launcher-play", @"launcher-import", @"launcher-options", @"launcher-saves"];
    for (NSUInteger i = 0; i < ids.count; i++) {
        UIView *control = ((UIStackView *)row).arrangedSubviews[i];
        if (![control isKindOfClass:UIButton.class]
            || ![control.accessibilityIdentifier isEqualToString:ids[i]]) return false;
        CGRect bounds = [control convertRect:control.bounds toView:overlay];
        if (CGRectGetHeight(bounds) < 44 || CGRectGetWidth(bounds) < 44
            || !CGRectContainsRect(CGRectInset(overlay.bounds, -0.5, -0.5), bounds)) return false;
        CGPoint point = [control convertPoint:CGPointMake(CGRectGetMidX(control.bounds),
            CGRectGetMidY(control.bounds)) toView:drawable];
        UIView *selected = [drawable hitTest:point withEvent:nil];
        if (((UIButton *)control).enabled && selected != control && ![selected isDescendantOfView:control])
            return false;
    }
    return true;
}

// Simulator smoke test. Use two actual SDL contexts, with the same overlay
// and button surviving both ways on the existing app window.
bool touchhle_ios_validate_landing_overlay(SDL_Window *window, const char *text,
                                           const char *subtitle) {
    @autoreleasepool {
        UIWindow *nativeWindow = touchhle_ios_window(window);
        if (!nativeWindow) return false;
        TouchHLEHostOverlay *overlay = host_overlay(nativeWindow);
        UIButton *button = settings_button(overlay);
        SDL_GLContext original = SDL_GL_GetCurrentContext();
        UIView *originalView = nativeWindow.rootViewController.view;
        if (!original || !originalView || !overlay || !button
            || !touchhle_ios_landing_set(window, text, subtitle)
            || !overlay_matches_drawable(nativeWindow, originalView, overlay, button)) return false;

        SDL_GLContext alternate = SDL_GL_CreateContext(window);
        if (!alternate) {
            fprintf(stderr, "[IOSHost] simulator overlay could not create second SDL context: %s\n",
                    SDL_GetError());
            return false;
        }
        UIView *alternateView = nativeWindow.rootViewController.view;
        bool switched = alternateView && alternateView != originalView
            && SDL_GL_MakeCurrent(window, original) == 0
            && touchhle_ios_activate_current_view(window) == 0
            && overlay_matches_drawable(nativeWindow, originalView, overlay, button)
            && SDL_GL_MakeCurrent(window, alternate) == 0
            && touchhle_ios_activate_current_view(window) == 0
            && overlay_matches_drawable(nativeWindow, alternateView, overlay, button);
        bool restored = SDL_GL_MakeCurrent(window, original) == 0
            && touchhle_ios_activate_current_view(window) == 0;
        SDL_GL_DeleteContext(alternate);
        return switched && restored
            && overlay_matches_drawable(nativeWindow, originalView, overlay, button);
    }
}
#endif
