/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
#import <UIKit/UIKit.h>
#import <objc/runtime.h>
#include "SDL.h"
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

extern UIWindow *touchhle_ios_window(SDL_Window *window);
extern void touchhle_ios_iap_action(uint32_t token, int32_t action);

static char offlineModulesKey;
@interface TouchHLEOfflineModules : UIView
@property(nonatomic, retain) NSDictionary *text;
@property(nonatomic, retain) UIButton *tab;
@property(nonatomic, retain) UIView *panel;
@property(nonatomic) uint64_t stationState;
- (void)refresh;
@end

@implementation TouchHLEOfflineModules
- (void)dealloc {
    [_text release];
    [_tab release];
    [_panel release];
    [super dealloc];
}
- (void)highlight:(UIButton *)button selected:(BOOL)selected {
    button.layer.borderWidth = selected ? 2 : 1;
    if (selected) {
        button.backgroundColor = [UIColor colorWithRed:.12 green:.32 blue:.40 alpha:1];
    }
}
- (void)activate:(UIButton *)sender {
    if (![sender isDescendantOfView:self]) return;
    touchhle_ios_iap_action((uint32_t)(self.stationState >> 32), (int32_t)sender.tag);
}
- (UIButton *)button:(NSString *)label action:(NSInteger)action font:(CGFloat)font {
    UIButton *button = [UIButton buttonWithType:UIButtonTypeSystem];
    [button setTitle:label forState:UIControlStateNormal];
    [button setTitleColor:[UIColor colorWithRed:.86 green:.98 blue:1 alpha:1] forState:UIControlStateNormal];
    button.titleLabel.font = [UIFont systemFontOfSize:font weight:UIFontWeightMedium];
    button.titleLabel.adjustsFontSizeToFitWidth = YES;
    button.titleLabel.minimumScaleFactor = .65;
    button.contentEdgeInsets = UIEdgeInsetsMake(0, 5, 0, 5);
    button.backgroundColor = [UIColor colorWithRed:.07 green:.16 blue:.22 alpha:1];
    button.layer.cornerRadius = 3;
    button.layer.borderWidth = 1;
    button.layer.borderColor = [UIColor colorWithRed:.4 green:.79 blue:.87 alpha:1].CGColor;
    button.tag = action;
    [button addTarget:self action:@selector(activate:) forControlEvents:UIControlEventTouchUpInside];
    return button;
}
- (void)label:(NSString *)value inView:(UIView *)view frame:(CGRect)frame font:(CGFloat)size {
    UILabel *label = [[[UILabel alloc] initWithFrame:frame] autorelease];
    label.text = value;
    label.font = [UIFont systemFontOfSize:size];
    label.adjustsFontSizeToFitWidth = YES;
    label.minimumScaleFactor = .6;
    label.textColor = [UIColor colorWithRed:.83 green:.91 blue:.96 alpha:1];
    [view addSubview:label];
}
- (UIView *)hitTest:(CGPoint)point withEvent:(UIEvent *)event {
    if ((self.stationState & 2) == 0 && !CGRectContainsPoint(self.tab.frame, point)) return nil;
    return [super hitTest:point withEvent:event];
}
- (void)refresh {
    [self.tab removeFromSuperview];
    [self.panel removeFromSuperview];
    self.tab = nil;
    self.panel = nil;
    if (self.stationState == 0 || !self.text) return;
    CGFloat w = self.bounds.size.width / 480, h = self.bounds.size.height / 320;
    CGFloat unit = MIN(w, h);
    self.tab = [self button:@"" action:0 font:11 * unit];
    self.tab.accessibilityLabel = self.text[@"tab"];
    self.tab.frame = CGRectMake(321*w, 112*h, 146*w, 28*h);
    self.tab.backgroundColor = UIColor.clearColor;
    self.tab.layer.borderWidth = (self.stationState & 1024) ? 2 : 0;
    // Replace the text inside the native tab and leave its download glyph visible.
    UIView *caption = [[[UIView alloc] initWithFrame:CGRectMake(29*w, 3*h, 110*w, 22*h)] autorelease];
    caption.userInteractionEnabled = NO;
    caption.backgroundColor = [UIColor colorWithRed:.07 green:.16 blue:.22 alpha:1];
    [self label:self.text[@"tab"] inView:caption frame:CGRectInset(caption.bounds, 4*w, 0) font:11*unit];
    [self.tab addSubview:caption];
    [self addSubview:self.tab];
    if ((self.stationState & 2) == 0) return;
    self.panel = [[[UIView alloc] initWithFrame:self.bounds] autorelease];
    [self addSubview:self.panel];
    UIView *body = [[[UIView alloc] initWithFrame:CGRectMake(14*w, 147*h, 454*w, 129*h)] autorelease];
    body.backgroundColor = [UIColor colorWithRed:.06 green:.14 blue:.19 alpha:1];
    body.layer.borderWidth = 1;
    body.layer.borderColor = self.tab.layer.borderColor;
    [self.panel addSubview:body];
    NSUInteger focus = (self.stationState >> 8) & 3;
    // The three page ids and action tags mirror ds_extras::View.
    NSUInteger page = (self.stationState >> 17) & 3;
    BOOL home = page == 0, wardrobe = page == 2;
    BOOL available = (self.stationState & (4 | 16)) == 0;
    BOOL inherit = (self.stationState & (1ULL << 19)) != 0;
    unsigned int visual = (unsigned int)((self.stationState >> 13) & 3) + 1;
    unsigned int owned = (unsigned int)((self.stationState >> 15) & 3) + 1;
    NSString *titleKey = home ? @"tab" : wardrobe ? @"wardrobe" : @"title";
    NSString *status = self.stationState & 4 ? @"reading" : self.stationState & 16 ? @"error"
        : self.stationState & 8 ? @"applied" : home ? @"homeHint" : !wardrobe ? @"ready"
        : owned == 1 ? @"onlySuit" : @"rigHint";
    if (wardrobe && available && (self.stationState & (1ULL << 22))) status = @"unsaved";
    [self label:self.text[titleKey] inView:body frame:CGRectMake(8*w, 2*h, 154*w, 22*h) font:13*unit];
    [self label:self.text[status] inView:body frame:CGRectMake(166*w, 2*h, 278*w, 22*h) font:11*unit];
    NSArray *options = self.text[@"switches"];
    if (home) {
        for (NSUInteger index = 0; index < 2; index++) {
            NSString *name = self.text[index ? @"wardrobe" : @"title"];
            NSString *hint = self.text[index ? @"suitsHint" : @"modulesHint"];
            UIButton *row = [self button:@"" action:13 + index font:13*unit];
            row.frame = CGRectMake(8*w, (26+49*index)*h, 438*w, 44*h);
            row.accessibilityLabel = name;
            row.accessibilityHint = hint;
            [self label:name inView:row frame:CGRectMake(10*w, 0, 135*w, 44*h) font:14*unit];
            [self label:hint inView:row frame:CGRectMake(150*w, 0, 252*w, 44*h) font:11*unit];
            [self label:@"›" inView:row frame:CGRectMake(414*w, 0, 20*w, 44*h) font:20*unit];
            [self highlight:row selected:available && focus == index];
            [body addSubview:row];
        }
    } else if (available && wardrobe && (self.stationState & 2048)) {
        NSString *appearance = [NSString stringWithFormat:@"%@  %u / %u",
                                     self.text[@"appearance"], visual, owned];
        NSString *defense = [NSString stringWithFormat:@"%@  %u",
                                 self.text[@"defense"], inherit ? owned : visual];
        UIButton *prev = [self button:@"‹" action:11 font:20*unit];
        UIButton *selector = [self button:appearance action:12 font:13*unit];
        UIButton *next = [self button:@"›" action:12 font:20*unit];
        prev.frame = CGRectMake(8*w, 26*h, 44*w, 44*h);
        selector.frame = CGRectMake(55*w, 26*h, 179*w, 44*h);
        next.frame = CGRectMake(237*w, 26*h, 44*w, 44*h);
        for (UIButton *control in @[prev,selector,next]) {
            [self highlight:control selected:focus == 0];
            [body addSubview:control];
        }
        [self label:defense inView:body frame:CGRectMake(294*w, 26*h, 149*w, 44*h) font:12*unit];
        UIButton *toggle = [self button:@"" action:15 font:12*unit];
        toggle.frame = CGRectMake(8*w, 75*h, 438*w, 44*h);
        toggle.accessibilityLabel = self.text[@"inherit"];
        toggle.accessibilityValue = options[inherit ? 1 : 0];
        [self label:self.text[@"inherit"] inView:toggle frame:CGRectMake(10*w, 0, 150*w, 44*h) font:13*unit];
        [self label:self.text[inherit ? @"usingBest" : @"usingWorn"] inView:toggle
              frame:CGRectMake(166*w, 0, 200*w, 44*h) font:11*unit];
        [self label:options[inherit ? 1 : 0] inView:toggle frame:CGRectMake(376*w, 0, 57*w, 44*h) font:13*unit];
        [self highlight:toggle selected:focus == 1];
        [body addSubview:toggle];
    } else if (available && page == 1) {
        NSArray *effects = self.text[@"effects"], *modules = self.text[@"modules"];
        NSArray *modifiers = @[@"+25%", @"−25%", @"+25%"];
        for (NSInteger item = 0; item < 3; item++) {
            BOOL enabled = (self.stationState & (32 << item)) != 0;
            NSString *title = [NSString stringWithFormat:@"%@   %@ %@   %@",
                modules[item], effects[item], modifiers[item], options[enabled ? 1 : 0]];
            UIButton *row = [self button:title action:2 + item font:11*unit];
            row.contentHorizontalAlignment = UIControlContentHorizontalAlignmentLeading;
            row.frame = CGRectMake(8*w, (26+33*item)*h, 438*w, 29*h);
            [self highlight:row selected:(NSUInteger)item == focus];
            [body addSubview:row];
        }
    }
    UIButton *back = [self button:self.text[@"back"] action:1 font:12*unit];
    back.frame = CGRectMake(15*w, 278*h, 127*w, 34*h);
    [self.panel addSubview:back];
    unsigned int profile = (unsigned int)((self.stationState >> 20) & 3);
    if (wardrobe && profile != 0) {
        NSString *archive = [NSString stringWithFormat:@"%@  %u", self.text[@"profile"], profile];
        [self label:archive inView:self.panel frame:CGRectMake(170*w, 278*h, 130*w, 34*h) font:12*unit];
    }
    UIButton *apply = [self button:self.text[home ? @"open" : @"apply"] action:home ? 8 : 5 font:12*unit];
    apply.frame = CGRectMake(314*w, 278*h, 139*w, 34*h);
    [self highlight:apply selected:available && !home && focus == (wardrobe ? 2 : 3)];
    [self.panel addSubview:apply];
}
@end

void touchhle_ios_iap_view(SDL_Window *window, uint64_t state, const char *text,
                           float x, float y, float width, float height) {
    if (![NSThread isMainThread]) return;
    UIWindow *host = touchhle_ios_window(window);
    UIView *root = host.rootViewController.view;
    if (!root || root.window != host) return;
    TouchHLEOfflineModules *view = objc_getAssociatedObject(host, &offlineModulesKey);
    if (!state) { view.hidden = YES; return; }
    CGRect bounds = root.bounds;
    CGRect target = CGRectMake(CGRectGetMinX(bounds) + bounds.size.width*x,
                               CGRectGetMinY(bounds) + bounds.size.height*y,
                               bounds.size.width*width, bounds.size.height*height);
    @autoreleasepool {
        if (!view) {
            view = [[[TouchHLEOfflineModules alloc] initWithFrame:target] autorelease];
            NSData *data = [NSData dataWithBytes:text length:strlen(text)];
            view.text = [NSJSONSerialization JSONObjectWithData:data options:0 error:NULL];
            objc_setAssociatedObject(host, &offlineModulesKey, view, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
        }
        BOOL attached = view.superview == root;
        if (!attached) [root addSubview:view];
        if (!attached || view.hidden || view.stationState != state || !CGRectEqualToRect(view.frame, target)) {
            view.frame = target;
            view.hidden = NO;
            view.stationState = state;
            [view refresh];
        }
    }
}

@interface TouchHLEWrappedText : UIView
@property(nonatomic, retain) NSTextStorage *storage;
@property(nonatomic) BOOL highlightChapterInitial;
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
    // The fitting loop replaces the entire attributed string on every pass.
    // Tint only the final title run, without changing the measured advances.
    if (self.highlightChapterInitial) {
        NSCharacterSet *visible = NSCharacterSet.whitespaceAndNewlineCharacterSet.invertedSet;
        NSRange first = [text rangeOfCharacterFromSet:visible];
        if (first.location != NSNotFound) {
            NSRange glyph = [text rangeOfComposedCharacterSequenceAtIndex:first.location];
            UIColor *red = [UIColor colorWithRed:235.0/255.0 green:42.0/255.0
                                           blue:48.0/255.0 alpha:CGColorGetAlpha(color.CGColor)];
            [self.storage addAttribute:NSForegroundColorAttributeName value:red range:glyph];
        }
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
@property(nonatomic) NSUInteger nativeRows;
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
        lines:(self.nativeRows ?: (self.chapter ? 1 : objective ? 2 : 3)) from:0.5 to:maxBodyFont lineHeight:lineSpacing];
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
    card.body.highlightChapterInitial = chapter;
    card.secondary.highlightChapterInitial = chapter;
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
                              uint64_t revision, uint32_t nativeRows, float opacity) {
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
    BOOL needsAttach = !view || view.superview != drawable;
    // An alpha-only update must not recreate or lay out any text.
    if (!needsAttach && view.subtitle.alpha != opacity) view.subtitle.alpha = opacity;
    if (!needsAttach && !view.hidden && view.revision == revision
        && CGRectEqualToRect(view.normalizedViewport, viewport)) return true;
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
        view.subtitle.nativeRows = nativeRows;
        view.subtitle.alpha = opacity;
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
        case 5: return chinese ? @"MSAA 解析" : @"MSAA resolve";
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
            NSArray<NSLayoutConstraint *> *previous = objc_getAssociatedObject(host, &trialLabelConstraintsKey);
            if (previous) [NSLayoutConstraint deactivateConstraints:previous];
            [label removeFromSuperview];
            [drawable addSubview:label];
            objc_setAssociatedObject(host, &trialGeometryKey, nil, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
            UILayoutGuide *safe = drawable.safeAreaLayoutGuide;
            NSArray<NSLayoutConstraint *> *constraints = @[
                [label.leadingAnchor constraintEqualToAnchor:safe.leadingAnchor constant:8],
                [label.topAnchor constraintEqualToAnchor:safe.topAnchor constant:6],
                [label.trailingAnchor constraintLessThanOrEqualToAnchor:safe.trailingAnchor constant:-8],
            ];
            [NSLayoutConstraint activateConstraints:constraints];
            objc_setAssociatedObject(host, &trialLabelConstraintsKey, constraints, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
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
