/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */
#import <UIKit/UIKit.h>
#import <OpenGLES/EAGL.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>
#import <TargetConditionals.h>
#import <objc/runtime.h>
#include "SDL.h"
#include "SDL_syswm.h"
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <mach/mach.h>
#include <stddef.h>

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
            return -1;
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
@property(nonatomic, copy) NSString *pickedPath;
@property(nonatomic) BOOL playRequested;
@property(nonatomic) int32_t folderAction;
- (void)chooseGame;
- (void)startGame;
- (void)chooseFolder:(int32_t)action;
@end

static BOOL launcherSettingsDirty;
static bool includedGamePresent;
static bool localGamePresent;
static int32_t gameSourceRequest;
static int32_t saveSlotRequest = -1;

typedef struct {
    uint32_t slot;
    uint32_t mask;
    uint32_t values[3];
} TouchHLESaveChange;

static TouchHLESaveChange saveChange;
static BOOL saveChangePending;
static NSURL *selectedFolder;
static int32_t selectedFolderAction;

typedef struct {
    int32_t fps;
    int32_t tier;
    uint32_t text_layers;
    uint32_t advanced_lighting;
} TouchHLEPortablePreferences;

typedef bool (*TouchHLEFolderAccess)(const char *, void *);
static NSString *const textureTierKey = @"DSTextureTier";

extern bool touchhle_ios_text_is_chinese(void);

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
    NSNumber *selected = [defaults objectForKey:key] ?: @(preset);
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

static UIMenu *textLayerMenu(void) {
    NSUserDefaults *defaults = [NSUserDefaults standardUserDefaults];
    NSInteger mask = [defaults integerForKey:@"DSHostTextLayers"];
    NSArray<NSString *> *titles = @[localized(@"Subtitles", @"字幕"),
        localized(@"Chapter Titles", @"章节标题"), localized(@"Objectives", @"任务目标")];
    NSMutableArray<UIAction *> *actions = [NSMutableArray arrayWithCapacity:titles.count];
    for (NSUInteger index = 0; index < titles.count; index++) {
        NSInteger bit = 1 << index;
        UIAction *action = [UIAction actionWithTitle:titles[index] image:nil identifier:nil
            handler:^(UIAction *item) {
                (void)item;
                NSInteger saved = [defaults integerForKey:@"DSHostTextLayers"];
                [defaults setInteger:saved ^ bit forKey:@"DSHostTextLayers"];
            }];
        action.state = (mask & bit) ? UIMenuElementStateOn : UIMenuElementStateOff;
        [actions addObject:action];
    }
    return [UIMenu menuWithTitle:localized(@"HD Text", @"高清文字") children:actions];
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

@implementation TouchHLEHostOverlay
- (void)dealloc {
    [_play release];
    [_importGame release];
    [_saves release];
    [_messageLabel release];
    [_pickedPath release];
    [super dealloc];
}

- (void)startGame { self.playRequested = YES; }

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

// SDL owns the window and replaces its controller's root view when activating
// other drawables. Keep one overlay alive for the lifetime of the native window.
static TouchHLEHostOverlay *host_overlay(UIWindow *window) {
    return objc_getAssociatedObject(window, &hostOverlayKey);
}

static void attach_overlay(TouchHLEHostOverlay *overlay, UIView *drawable) {
    if (!overlay || !drawable || overlay.superview == drawable) return;
    [overlay removeFromSuperview];
    [drawable addSubview:overlay];
    UILayoutGuide *safe = drawable.safeAreaLayoutGuide;
    [NSLayoutConstraint activateConstraints:@[
        [overlay.leadingAnchor constraintEqualToAnchor:safe.leadingAnchor],
        [overlay.trailingAnchor constraintEqualToAnchor:safe.trailingAnchor],
        [overlay.topAnchor constraintEqualToAnchor:safe.topAnchor],
        [overlay.bottomAnchor constraintEqualToAnchor:safe.bottomAnchor],
    ]];
}

static TouchHLESettingsButton *settings_button(TouchHLEHostOverlay *overlay) {
    for (UIView *subview in overlay.subviews) {
        if ([subview isKindOfClass:[TouchHLESettingsButton class]])
            return (TouchHLESettingsButton *)subview;
    }
    return nil;
}

bool touchhle_ios_landing_set(SDL_Window *sdlWindow, const char *text, const char *subtitle) {
    UIWindow *window = touchhle_ios_window(sdlWindow);
    UIView *view = window.rootViewController.view;
    if (!view) return false;
    @autoreleasepool {
        TouchHLEHostOverlay *overlay = host_overlay(window);
        if (overlay) {
            overlay.messageLabel.text = [NSString stringWithUTF8String:text];
            UIButton *button = settings_button(overlay);
            UIButtonConfiguration *configuration = button.configuration;
            configuration.subtitle = [NSString stringWithUTF8String:subtitle];
            button.configuration = configuration;
            attach_overlay(overlay, view);
            return true;
        }
        overlay = [[TouchHLEHostOverlay alloc] initWithFrame:CGRectZero];
        overlay.translatesAutoresizingMaskIntoConstraints = NO;
        overlay.backgroundColor = launcherColor(launcherBackground);
        overlay.overrideUserInterfaceStyle = UIUserInterfaceStyleDark;

        UILabel *brand = [[[UILabel alloc] init] autorelease];
        brand.text = @"DEAD SPACE";
        brand.font = [UIFont monospacedSystemFontOfSize:25 weight:UIFontWeightBold];
        brand.textColor = launcherColor(launcherText);
        brand.accessibilityTraits |= UIAccessibilityTraitHeader;
        UILabel *section = [[[UILabel alloc] init] autorelease];
        section.text = localized(@"GAME DATA", @"游戏资料");
        section.font = [UIFont systemFontOfSize:13 weight:UIFontWeightSemibold];
        section.textColor = launcherColor(launcherAccent);
        section.accessibilityTraits |= UIAccessibilityTraitHeader;
        UILabel *label = [[[UILabel alloc] init] autorelease];
        label.userInteractionEnabled = NO;
        label.numberOfLines = 0;
        label.textColor = launcherColor(launcherText);
        label.font = [UIFont preferredFontForTextStyle:UIFontTextStyleBody];
        label.text = [NSString stringWithUTF8String:text];
        overlay.messageLabel = label;

        UIStackView *card = [[[UIStackView alloc] initWithArrangedSubviews:@[section, label]] autorelease];
        card.axis = UILayoutConstraintAxisVertical;
        card.spacing = 6;
        card.layoutMarginsRelativeArrangement = YES;
        card.layoutMargins = UIEdgeInsetsMake(14, 14, 14, 14);
        card.backgroundColor = launcherColor(launcherPanel);
        card.layer.borderColor = launcherColor(launcherLine).CGColor;
        card.layer.borderWidth = 1;
        card.layer.cornerRadius = 8;
        UIStackView *body = [[[UIStackView alloc] initWithArrangedSubviews:@[brand, card]] autorelease];
        body.translatesAutoresizingMaskIntoConstraints = NO;
        body.axis = UILayoutConstraintAxisVertical;
        body.spacing = 14;
        UIScrollView *scroll = [[[UIScrollView alloc] init] autorelease];
        scroll.translatesAutoresizingMaskIntoConstraints = NO;
        [scroll addSubview:body];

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
        NSMutableArray<UIAction *> *slots = [NSMutableArray arrayWithCapacity:3];
        for (int32_t slot = 0; slot < 3; slot++) {
            [slots addObject:[UIAction actionWithTitle:[NSString stringWithFormat:localized(@"Story Slot %d", @"剧情存档 %d"), slot + 1]
                image:nil identifier:nil handler:^(UIAction *action) {
                    (void)action;
                    saveSlotRequest = slot;
                }]];
        }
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
                        @[localized(@"Unlimited", @"无上限"), localized(@"Game Options", @"游戏设置"), @"30 FPS", @"60 FPS", @"70 FPS"],
                        @[@(-1), @0, @30, @60, @70], -1),
                    numberMenu(localized(@"Advanced Lighting", @"高级光影"), nativeEffectsKey,
                        @[localized(@"On (4S device profile)", @"开启（4S 设备配置）"),
                          localized(@"Off (3GS device profile)", @"关闭（3GS 设备配置）")],
                        @[@1, @0], 1),
                    textLayerMenu(),
                    numberMenu(localized(@"Texture Tier on Import", @"导入纹理档位"), textureTierKey,
                        @[localized(@"Original", @"原版"), @"2×", @"4×", @"6×"], @[@0, @2, @4, @6], 2),
                ]];
                if (includedGamePresent && localGamePresent) {
                    UIAction *included = [UIAction actionWithTitle:localized(@"Use Included Game", @"使用内置游戏") image:nil identifier:nil
                        handler:^(UIAction *action) { (void)action; gameSourceRequest = 1; }];
                    UIAction *local = [UIAction actionWithTitle:localized(@"Use Local Game", @"使用本地游戏") image:nil identifier:nil
                        handler:^(UIAction *action) { (void)action; gameSourceRequest = 2; }];
                    [items addObject:[UIMenu menuWithTitle:localized(@"Game Data", @"游戏资料") children:@[included, local]]];
                }
                complete(items);
            }]
        ]];
        UIStackView *actions = [[UIStackView alloc]
            initWithArrangedSubviews:@[overlay.play, overlay.importGame, options, overlay.saves]];
        actions.translatesAutoresizingMaskIntoConstraints = NO;
        actions.axis = UILayoutConstraintAxisHorizontal;
        actions.distribution = UIStackViewDistributionFillEqually;
        actions.spacing = 8;
        [overlay addSubview:scroll];
        [overlay addSubview:actions];
        [overlay addSubview:button];
        [NSLayoutConstraint activateConstraints:@[
            [scroll.leadingAnchor constraintEqualToAnchor:overlay.leadingAnchor constant:16],
            [scroll.trailingAnchor constraintEqualToAnchor:overlay.trailingAnchor constant:-16],
            [scroll.topAnchor constraintEqualToAnchor:overlay.topAnchor constant:14],
            [scroll.bottomAnchor constraintEqualToAnchor:actions.topAnchor constant:-8],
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
    return requested;
}

void touchhle_ios_landing_sources(bool included, bool local) {
    includedGamePresent = included;
    localGamePresent = local;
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
    id value = [[NSUserDefaults standardUserDefaults] objectForKey:textureTierKey];
    return [value isKindOfClass:NSNumber.class] ? [value intValue] : 2;
}

int32_t touchhle_ios_landing_take_save_slot(void) {
    int32_t request = saveSlotRequest;
    saveSlotRequest = -1;
    return request;
}

bool touchhle_ios_landing_take_save_change(TouchHLESaveChange *change) {
    if (!saveChangePending) return false;
    *change = saveChange;
    saveChangePending = NO;
    return true;
}

void touchhle_ios_landing_show_save(SDL_Window *window, uint32_t slot,
                                   uint32_t present, const uint32_t *values) {
    UIViewController *root = touchhle_ios_window(window).rootViewController;
    if (!root || root.presentedViewController) return;
    NSString *title = [NSString stringWithFormat:localized(@"Story Slot %u", @"剧情存档 %u"), slot + 1];
    UIAlertController *editor = [UIAlertController alertControllerWithTitle:title
        message:localized(@"Credits · Power Nodes · RIG Level (0–4)", @"信用点 · 能量节点 · 护甲等级（0–4）")
        preferredStyle:UIAlertControllerStyleAlert];
    const uint32_t initial0 = values[0], initial1 = values[1], initial2 = values[2];
    NSArray<NSString *> *names = @[localized(@"Credits", @"信用点"),
        localized(@"Power Nodes", @"能量节点"), localized(@"RIG Level", @"护甲等级")];
    for (NSUInteger field = 0; field < names.count; field++) {
        NSString *name = names[field];
        BOOL available = (present & (1 << field)) != 0;
        uint32_t initial = values[field];
        [editor addTextFieldWithConfigurationHandler:^(UITextField *box) {
            box.accessibilityLabel = name;
            box.keyboardType = UIKeyboardTypeNumberPad;
            box.placeholder = name;
            box.text = available ? [NSString stringWithFormat:@"%u", initial] : nil;
            box.enabled = available;
        }];
    }
    NSArray<UITextField *> *fields = editor.textFields;
    [editor addAction:[UIAlertAction actionWithTitle:localized(@"Cancel", @"取消") style:UIAlertActionStyleCancel handler:nil]];
    [editor addAction:[UIAlertAction actionWithTitle:localized(@"Save", @"保存") style:UIAlertActionStyleDefault
        handler:^(UIAlertAction *action) {
            (void)action;
            uint32_t original[] = {initial0, initial1, initial2};
            uint32_t limits[] = {9999999, 99999, 4};
            TouchHLESaveChange change = {.slot = slot, .mask = 0, .values = {0, 0, 0}};
            for (NSUInteger field = 0; field < 3; field++) {
                if ((present & (1 << field)) == 0) continue;
                NSScanner *scan = [NSScanner scannerWithString:fields[field].text ?: @""];
                long long number = 0;
                if (![scan scanLongLong:&number] || !scan.isAtEnd || number < 0 || number > limits[field]) {
                    UIAlertController *error = [UIAlertController alertControllerWithTitle:localized(@"Invalid save value", @"存档数值无效")
                        message:[NSString stringWithFormat:localized(@"%@ must be in 0–%u.", @"%@必须在 0–%u 之间。"), names[field], limits[field]]
                        preferredStyle:UIAlertControllerStyleAlert];
                    [error addAction:[UIAlertAction actionWithTitle:localized(@"OK", @"确定") style:UIAlertActionStyleCancel handler:nil]];
                    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, 350 * NSEC_PER_MSEC),
                        dispatch_get_main_queue(), ^{ [root presentViewController:error animated:YES completion:nil]; });
                    return;
                }
                if ((uint32_t)number != original[field]) {
                    change.values[field] = (uint32_t)number;
                    change.mask |= 1 << field;
                }
            }
            if (change.mask != 0) {
                saveChange = change;
                saveChangePending = YES;
            }
        }]];
    [root presentViewController:editor animated:YES completion:nil];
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
    NSInteger tier = touchhle_ios_landing_tier();
    out->fps = (fps == -1 || fps == 30 || fps == 60 || fps == 70) ? (int32_t)fps : 0;
    out->tier = (tier == 0 || tier == 4 || tier == 6) ? (int32_t)tier : 2;
    out->text_layers = (uint32_t)[defaults integerForKey:@"DSHostTextLayers"] & 7;
    out->advanced_lighting = touchhle_ios_advanced_lighting_preference() ? 1 : 0;
}

bool touchhle_ios_set_portable_preferences(const TouchHLEPortablePreferences *values) {
    NSUserDefaults *defaults = [NSUserDefaults standardUserDefaults];
    [defaults setInteger:values->fps forKey:@"DSHostFrameRateLimit"];
    [defaults setInteger:values->tier forKey:textureTierKey];
    [defaults setInteger:values->text_layers forKey:@"DSHostTextLayers"];
    [defaults setInteger:values->advanced_lighting forKey:nativeEffectsKey];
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
