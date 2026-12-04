/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */
#import <Foundation/Foundation.h>
#import <CoreVideo/CoreVideo.h>
#import <OpenGLES/EAGL.h>
#import <OpenGLES/ES2/gl.h>
#import <OpenGLES/ES2/glext.h>
#import <UIKit/UIKit.h>
#import <dispatch/dispatch.h>
#include <dlfcn.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef struct SDL_Window SDL_Window;
extern SDL_Window *SDL_GL_GetCurrentWindow(void);
extern void *SDL_GL_GetCurrentContext(void);
extern int SDL_GL_MakeCurrent(SDL_Window *, void *);

typedef struct {
    EAGLContext *context;
    CVOpenGLESTextureCacheRef cache;
    CVOpenGLESTextureRef texture;
    bool sync_checked;
    bool sync_supported;
} TextureView;

typedef struct {
    CVPixelBufferRef pixels;
    TextureView producer;
    TextureView consumer;
} PresentSurface;

static EAGLRenderingAPI surface_api(bool producer) {
    return producer ? kEAGLRenderingAPIOpenGLES2 : kEAGLRenderingAPIOpenGLES1;
}

static bool has_apple_sync(const char *extensions) {
    static const char name[] = "GL_APPLE_sync";
    const size_t length = sizeof(name) - 1;
    if (!extensions)
        return false;
    for (const char *token = extensions; (token = strstr(token, name)); token += length) {
        if ((token == extensions || token[-1] == ' ') &&
            (token[length] == ' ' || token[length] == '\0'))
            return true;
    }
    return false;
}

typedef struct {
    GLsync (*fence)(GLenum, GLbitfield);
    GLenum (*wait)(GLsync, GLbitfield, GLuint64);
    void (*destroy)(GLsync);
} SurfaceSyncFunctions;

static SurfaceSyncFunctions surface_sync_functions(void) {
    static SurfaceSyncFunctions functions;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        functions = (SurfaceSyncFunctions){
            dlsym(RTLD_DEFAULT, "glFenceSyncAPPLE"),
            dlsym(RTLD_DEFAULT, "glClientWaitSyncAPPLE"),
            dlsym(RTLD_DEFAULT, "glDeleteSyncAPPLE"),
        };
    });
    return functions;
}

// Extension support is context-specific. Exported symbols alone do not imply it.
bool touchhle_ios_surface_sync_support(bool producer, bool *advertised, bool *fence_sync,
                                      bool *client_wait_sync, bool *delete_sync) {
    EAGLContext *context = EAGLContext.currentContext;
    if (!context || context.API != surface_api(producer))
        return false;
    SurfaceSyncFunctions functions = surface_sync_functions();
    *advertised = has_apple_sync((const char *)glGetString(GL_EXTENSIONS));
    *fence_sync = functions.fence != NULL;
    *client_wait_sync = functions.wait != NULL;
    *delete_sync = functions.destroy != NULL;
    return true;
}

bool touchhle_ios_surface_sync_probe_begin(bool producer, void **context_out,
                                          void **fence_out, uint32_t *wait_out) {
    EAGLContext *context = EAGLContext.currentContext;
    if (!context || context.API != surface_api(producer) ||
        !has_apple_sync((const char *)glGetString(GL_EXTENSIONS)))
        return false;
    SurfaceSyncFunctions functions = surface_sync_functions();
    if (!functions.fence || !functions.wait || !functions.destroy)
        return false;
    GLsync fence = functions.fence(GL_SYNC_GPU_COMMANDS_COMPLETE_APPLE, 0);
    if (fence) {
        glFlush();
        *context_out = context;
        *fence_out = fence;
        *wait_out = functions.wait(fence, 0, 0);
    }
    return true;
}

// Called immediately after the path's existing Finish, in the same context.
bool touchhle_ios_surface_sync_probe_end(void *context, void *fence, uint32_t *wait_out) {
    if (EAGLContext.currentContext != (EAGLContext *)context)
        return false;
    SurfaceSyncFunctions functions = surface_sync_functions();
    *wait_out = functions.wait(fence, 0, 0);
    functions.destroy(fence);
    return true;
}

typedef struct ProducerFence {
    EAGLContext *context;
    SurfaceSyncFunctions functions;
    GLsync fence;
    CVPixelBufferRef pixels;
    CVOpenGLESTextureRef texture;
    struct ProducerFence *next;
} ProducerFence;

// Pending GL work retains its pixel storage until it can be drained in the
// foreground. This is only accessed on the iOS UI thread.
static ProducerFence *deferred_fences;
static unsigned int fence_count;
static _Atomic(bool) gl_context_untrusted;

enum {
    DS_CONTEXT_REBOUND = 0xD501,
    DS_CONTEXT_UNTRUSTED = 0xD502,
};

bool touchhle_ios_surface_context_trusted(void) {
    return !gl_context_untrusted;
}

bool touchhle_ios_surface_async_foreground(void) {
    return NSThread.isMainThread &&
        UIApplication.sharedApplication.applicationState == UIApplicationStateActive;
}

// A CA timer may find a pending copy with the compositor context current.
// Scope the native EAGL switch without changing SDL's selected window/context.
static bool enter_context(EAGLContext *context, EAGLContext **previous) {
    *previous = [EAGLContext.currentContext retain];
    if (gl_context_untrusted) {
        [*previous release];
        return false;
    }
    if (*previous == context)
        return true;
    if (*previous)
        glFlush();
    if ([EAGLContext setCurrentContext:context] && EAGLContext.currentContext == context)
        return true;
    if (EAGLContext.currentContext != *previous)
        gl_context_untrusted = true;
    [*previous release];
    return false;
}

// SDL caches the old pair in TLS. A direct SDL rebind would early-out,
// so detach first and verify both the cache and the native EAGL context.
static bool rebind_sdl_context(void *expected) {
    void *sdl_context = SDL_GL_GetCurrentContext();
    SDL_Window *window = SDL_GL_GetCurrentWindow();
    if (sdl_context != expected || (expected && !window))
        return false;
    if (SDL_GL_MakeCurrent(NULL, NULL) != 0 || SDL_GL_GetCurrentContext() != NULL)
        return false;
    if (EAGLContext.currentContext &&
        (![EAGLContext setCurrentContext:nil] || EAGLContext.currentContext))
        return false;
    if (expected && SDL_GL_MakeCurrent(window, expected) != 0)
        return false;
    return SDL_GL_GetCurrentContext() == expected &&
        (void *)EAGLContext.currentContext == expected &&
        (!expected || SDL_GL_GetCurrentWindow() == window);
}

static uint32_t leave_context(EAGLContext *context, EAGLContext *previous) {
    uint32_t result = 0;
    if ((previous != context && ![EAGLContext setCurrentContext:previous]) ||
        EAGLContext.currentContext != previous) {
        if (rebind_sdl_context(previous)) {
            result = DS_CONTEXT_REBOUND;
        } else {
            gl_context_untrusted = true;
            result = DS_CONTEXT_UNTRUSTED;
        }
    }
    [previous release];
    return result;
}

void *touchhle_ios_surface_producer_fence_create(void *surface) {
    // A driver that never signals can keep at most two sets of storage
    // quarantined. A third submission falls back to synchronous presentation.
    if (!touchhle_ios_surface_async_foreground() || gl_context_untrusted || fence_count >= 2)
        return NULL;
    EAGLContext *context = EAGLContext.currentContext;
    PresentSurface *target = surface;
    TextureView *view = &target->producer;
    if (!context || context.API != kEAGLRenderingAPIOpenGLES2 ||
        context != view->context || !view->texture)
        return NULL;
    if (!view->sync_checked) {
        view->sync_supported = has_apple_sync((const char *)glGetString(GL_EXTENSIONS));
        view->sync_checked = true;
    }
    if (!view->sync_supported)
        return NULL;
    SurfaceSyncFunctions functions = surface_sync_functions();
    if (!functions.fence || !functions.wait || !functions.destroy)
        return NULL;
    ProducerFence *pending = calloc(1, sizeof(*pending));
    if (!pending)
        return NULL;
    pending->fence = functions.fence(GL_SYNC_GPU_COMMANDS_COMPLETE_APPLE, 0);
    if (!pending->fence) {
        free(pending);
        return NULL;
    }
    pending->context = [context retain];
    pending->functions = functions;
    pending->pixels = CVPixelBufferRetain(target->pixels);
    pending->texture = (CVOpenGLESTextureRef)CFRetain(view->texture);
    fence_count++;
    glFlush();
    return pending;
}

uint32_t touchhle_ios_surface_producer_fence_poll(void *ptr) {
    if (!touchhle_ios_surface_async_foreground())
        return GL_TIMEOUT_EXPIRED_APPLE;
    ProducerFence *pending = ptr;
    EAGLContext *previous;
    if (!enter_context(pending->context, &previous))
        return gl_context_untrusted ? DS_CONTEXT_UNTRUSTED : GL_WAIT_FAILED_APPLE;
    GLenum wait = pending->functions.wait(pending->fence, 0, 0);
    if (wait == GL_ALREADY_SIGNALED_APPLE || wait == GL_CONDITION_SATISFIED_APPLE) {
        pending->functions.destroy(pending->fence);
        pending->fence = NULL;
    }
    uint32_t restore = leave_context(pending->context, previous);
    return restore ? restore : wait;
}

static void release_producer_fence(ProducerFence *pending) {
    [pending->context release];
    CFRelease(pending->texture);
    CVPixelBufferRelease(pending->pixels);
    fence_count--;
    free(pending);
}

void touchhle_ios_surface_producer_fence_release(void *ptr) {
    ProducerFence *pending = ptr;
    if (!NSThread.isMainThread) {
        dispatch_async(dispatch_get_main_queue(), ^{
            touchhle_ios_surface_producer_fence_release(pending);
        });
        return;
    }
    if (pending->fence) {
        // Never wait synchronously on an abandoned or timed-out copy. Keep
        // its source context, texture view and pixel storage until signaled.
        pending->next = deferred_fences;
        deferred_fences = pending;
        return;
    }
    release_producer_fence(pending);
}

bool touchhle_ios_surface_consumer_is_current(void *ptr) {
    PresentSurface *surface = ptr;
    return surface->consumer.texture && surface->consumer.context == EAGLContext.currentContext;
}

bool touchhle_ios_surface_finish_previous_consumer(void *ptr) {
    PresentSurface *surface = ptr;
    EAGLContext *context = surface->consumer.context;
    if (!context || gl_context_untrusted || !touchhle_ios_surface_async_foreground())
        return false;
    EAGLContext *previous;
    if (!enter_context(context, &previous))
        return false;
    glFinish();
    return leave_context(context, previous) != DS_CONTEXT_UNTRUSTED;
}

uintptr_t touchhle_ios_surface_current_context(void) {
    if (gl_context_untrusted || !touchhle_ios_surface_async_foreground())
        return 0;
    EAGLContext *context = EAGLContext.currentContext;
    ProducerFence **slot = &deferred_fences;
    while (*slot) {
        ProducerFence *pending = *slot;
        GLenum wait = context == pending->context ?
            pending->functions.wait(pending->fence, 0, 0) : GL_TIMEOUT_EXPIRED_APPLE;
        if (wait != GL_ALREADY_SIGNALED_APPLE && wait != GL_CONDITION_SATISFIED_APPLE) {
            slot = &pending->next;
            continue;
        }
        *slot = pending->next;
        pending->functions.destroy(pending->fence);
        release_producer_fence(pending);
    }
    return (uintptr_t)context;
}

static void release_view(TextureView *view) {
    if (view->texture)
        CFRelease(view->texture);
    if (view->cache)
        CFRelease(view->cache);
    [view->context release];
    *view = (TextureView){0};
}

void *touchhle_ios_surface_create(uint32_t width, uint32_t height) {
    @autoreleasepool {
        PresentSurface *surface = calloc(1, sizeof(*surface));
        if (!surface)
            return NULL;
        NSDictionary *attrs = @{
            (id)kCVPixelBufferIOSurfacePropertiesKey: @{},
            (id)kCVPixelBufferOpenGLESCompatibilityKey: @YES
        };
        CVReturn status = CVPixelBufferCreate(
            kCFAllocatorDefault, width, height, kCVPixelFormatType_32BGRA,
            (CFDictionaryRef)attrs, &surface->pixels);
        if (status != kCVReturnSuccess) {
            free(surface);
            return NULL;
        }
        return surface;
    }
}

void touchhle_ios_surface_release(void *ptr) {
    PresentSurface *surface = ptr;
    release_view(&surface->producer);
    release_view(&surface->consumer);
    CFRelease(surface->pixels);
    free(surface);
}

// The textures have separate GL names. Only their image storage is shared.
uint32_t touchhle_ios_surface_texture(void *ptr, bool producer, int32_t *status_out) {
    @autoreleasepool {
        PresentSurface *surface = ptr;
        EAGLContext *context = EAGLContext.currentContext;
        if (!context || context.API != surface_api(producer)) {
            *status_out = kCVReturnInvalidArgument;
            return 0;
        }
        TextureView *view = producer ? &surface->producer : &surface->consumer;
        if (context == view->context && view->texture)
            return CVOpenGLESTextureGetName(view->texture);

        release_view(view);
        GLint old_texture = 0;
        glGetIntegerv(GL_TEXTURE_BINDING_2D, &old_texture);
        CVReturn status = CVOpenGLESTextureCacheCreate(
            kCFAllocatorDefault, NULL, context, NULL, &view->cache);
        if (status == kCVReturnSuccess) {
            status = CVOpenGLESTextureCacheCreateTextureFromImage(
                kCFAllocatorDefault, view->cache, surface->pixels, NULL,
                GL_TEXTURE_2D, GL_RGBA, (GLsizei)CVPixelBufferGetWidth(surface->pixels),
                (GLsizei)CVPixelBufferGetHeight(surface->pixels), GL_BGRA,
                GL_UNSIGNED_BYTE, 0, &view->texture);
        }
        GLuint texture = 0;
        if (status == kCVReturnSuccess && view->texture &&
            CVOpenGLESTextureGetTarget(view->texture) == GL_TEXTURE_2D) {
            texture = CVOpenGLESTextureGetName(view->texture);
            glBindTexture(GL_TEXTURE_2D, texture);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
        }
        glBindTexture(GL_TEXTURE_2D, (GLuint)old_texture);
        if (texture == 0) {
            release_view(view);
            *status_out = status == kCVReturnSuccess ? kCVReturnInvalidArgument : status;
            return 0;
        }
        view->context = [context retain];
        return texture;
    }
}
