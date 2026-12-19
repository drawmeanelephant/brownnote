// AppKit is confined to the helper's main thread. The helper owns the window
// until its plug view has detached, even when the user closes the window.
#import <AppKit/AppKit.h>

typedef void (*Focus)(void *, bool);
typedef bool (*Resize)(void *, int32_t *, int32_t *, bool);

@interface BrownnoteEditorWindow : NSWindow <NSWindowDelegate>
@property(nonatomic) void *plugin;
@property(nonatomic) Focus focusPlugin;
@property(nonatomic) Resize resizePlugin;
@property(nonatomic) BOOL settingSize;
@end

@implementation BrownnoteEditorWindow
- (BOOL)windowShouldClose:(NSWindow *)sender {
    [sender orderOut:nil];
    return NO;
}

- (void)windowDidBecomeKey:(NSNotification *)notification {
    if (_plugin) _focusPlugin(_plugin, true);
}

- (void)windowDidResignKey:(NSNotification *)notification {
    if (_plugin) _focusPlugin(_plugin, false);
}

- (NSSize)windowWillResize:(NSWindow *)sender toSize:(NSSize)size {
    if (_settingSize || !_plugin) return size;
    NSRect content = [self contentRectForFrameRect:NSMakeRect(0, 0, size.width, size.height)];
    int32_t w = round(content.size.width), h = round(content.size.height);
    if (!_resizePlugin(_plugin, &w, &h, true)) return self.frame.size;
    return [self frameRectForContentRect:NSMakeRect(0, 0, w, h)].size;
}

- (void)windowDidResize:(NSNotification *)notification {
    if (_settingSize || !_plugin) return;
    NSSize size = self.contentView.bounds.size;
    int32_t w = round(size.width), h = round(size.height);
    _resizePlugin(_plugin, &w, &h, false);
}
@end

bool bn_app_init(void) {
    if (![NSThread isMainThread]) return false;
    @autoreleasepool {
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
        [NSApp finishLaunching];
        return true;
    }
}

void bn_app_pump(void) {
    if (![NSThread isMainThread] || !NSApp) return;
    @autoreleasepool {
        for (int i = 0; i < 16; i++) {
            NSEvent *event = [NSApp nextEventMatchingMask:NSEventMaskAny
                untilDate:[NSDate distantPast] inMode:NSDefaultRunLoopMode dequeue:YES];
            if (!event) break;
            [NSApp sendEvent:event];
        }
        [NSApp updateWindows];
    }
}

void *bn_window_create(int32_t w, int32_t h, bool resizable, void *plugin, Focus focus, Resize resize) {
    @autoreleasepool {
        NSWindowStyleMask style = NSWindowStyleMaskTitled | NSWindowStyleMaskClosable |
            NSWindowStyleMaskMiniaturizable;
        if (resizable) style |= NSWindowStyleMaskResizable;
        BrownnoteEditorWindow *window = [[BrownnoteEditorWindow alloc]
            initWithContentRect:NSMakeRect(0, 0, w, h) styleMask:style
            backing:NSBackingStoreBuffered defer:NO];
        window.title = @"Brownnote — VST3";
        window.releasedWhenClosed = NO;
        window.plugin = plugin;
        window.focusPlugin = focus;
        window.resizePlugin = resize;
        window.delegate = window;
        [window center];
        return (__bridge_retained void *)window;
    }
}

void *bn_window_parent(void *handle) {
    return (__bridge void *)[(__bridge NSWindow *)handle contentView];
}

void bn_window_resize(void *handle, int32_t w, int32_t h) {
    BrownnoteEditorWindow *window = (__bridge BrownnoteEditorWindow *)handle;
    window.settingSize = YES;
    [window setContentSize:NSMakeSize(w, h)];
    window.settingSize = NO;
}

void bn_window_show(void *handle) {
    @autoreleasepool {
        NSWindow *window = (__bridge NSWindow *)handle;
        [window makeKeyAndOrderFront:nil];
        [NSApp activateIgnoringOtherApps:YES];
    }
}

bool bn_window_visible(void *handle) {
    return [(__bridge NSWindow *)handle isVisible];
}

void bn_window_destroy(void *handle) {
    @autoreleasepool {
        BrownnoteEditorWindow *window = (__bridge_transfer BrownnoteEditorWindow *)handle;
        window.plugin = NULL;
        window.delegate = nil;
        [window close];
    }
}
