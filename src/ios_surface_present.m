/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */
#import <Foundation/Foundation.h>
#import <CoreVideo/CoreVideo.h>
#import <OpenGLES/EAGL.h>
#import <OpenGLES/ES2/gl.h>
#import <OpenGLES/ES2/glext.h>
#import <UIKit/UIKit.h>
#import <dispatch/dispatch.h>
#include <dlfcn.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

typedef struct SDL_Window SDL_Window;
extern SDL_Window *SDL_GL_GetCurrentWindow(void);
extern void *SDL_GL_GetCurrentContext(void);
extern int SDL_GL_MakeCurrent(SDL_Window *, void *);


// The diagnostics button captures only the live SDL drawable. Never read the
// guest's offscreen FBO or a PBO, or keep an old drawable across scene changes.
extern int touchhle_ios_default_framebuffer(unsigned int *framebuffer);
extern int touchhle_ios_trial_color_size(SDL_Window *window, int *width, int *height);
int touchhle_ios_frame_dump_read(SDL_Window *window, uint32_t x, uint32_t y,
                                 uint32_t width, uint32_t height,
                                 uint8_t *rgba, size_t length) {
    if (!window || SDL_GL_GetCurrentWindow() != window || !SDL_GL_GetCurrentContext()
        || !rgba || !width || !height || width > length / 4 / height
        || (size_t)width * height * 4 != length) return -1;
    int w = 0, h = 0;
    unsigned int drawable = 0;
    if (touchhle_ios_default_framebuffer(&drawable) != 0 || !drawable
        || touchhle_ios_trial_color_size(window, &w, &h) != 0 || w <= 0 || h <= 0
        || x >= (uint32_t)w || width > (uint32_t)w - x
        || y >= (uint32_t)h || height > (uint32_t)h - y) return -2;
    EAGLContext *context = [EAGLContext currentContext];
    if (!context) return -3;
    BOOL es3 = context.API == kEAGLRenderingAPIOpenGLES3;
    if (es3) {
        // Non-default pack parameters can redirect or overrun a tight buffer.
        const GLenum names[] = {0x88ed, 0x0d02, 0x0d03, 0x0d04};
        for (size_t i = 0; i < sizeof(names)/sizeof(names[0]); i++) {
            GLint value = -1;
            glGetIntegerv(names[i], &value);
            if (value != 0) return -4;
        }
    }
    const char *extensions = es3 ? NULL : (const char *)glGetString(GL_EXTENSIONS);
    BOOL split = es3 || (extensions && strstr(extensions, "GL_APPLE_framebuffer_multisample"));
    GLint bound = 0;
    glGetIntegerv(split ? GL_READ_FRAMEBUFFER_BINDING_APPLE : GL_FRAMEBUFFER_BINDING, &bound);
    if ((GLuint)bound != drawable) return -5;
    GLint alignment = 0;
    glGetIntegerv(GL_PACK_ALIGNMENT, &alignment);
    if (alignment != 1 && alignment != 2 && alignment != 4 && alignment != 8) return -6;
    if (alignment != 4) glPixelStorei(GL_PACK_ALIGNMENT, 4);
    glReadPixels((GLint)x, (GLint)y, (GLsizei)width, (GLsizei)height,
                 GL_RGBA, GL_UNSIGNED_BYTE, rgba);
    if (alignment != 4) glPixelStorei(GL_PACK_ALIGNMENT, alignment);
    GLenum error = glGetError();
    return error == GL_NO_ERROR ? 0 : (int)error;
}

typedef struct ProtectedTexture {
    EAGLSharegroup *group;
    GLuint name;
    struct ProtectedTexture *next;
} ProtectedTexture;

static ProtectedTexture *protected_textures;
static pthread_mutex_t protected_textures_lock = PTHREAD_MUTEX_INITIALIZER;

static void protect_texture(ProtectedTexture *entry, EAGLContext *context, GLuint name) {
    if (!name)
        return;
    pthread_mutex_lock(&protected_textures_lock);
    *entry = (ProtectedTexture){.group = context.sharegroup, .name = name,
                               .next = protected_textures};
    protected_textures = entry;
    pthread_mutex_unlock(&protected_textures_lock);
}

static void unprotect_texture(ProtectedTexture *entry) {
    if (!entry->name)
        return;
    pthread_mutex_lock(&protected_textures_lock);
    ProtectedTexture **cursor = &protected_textures;
    while (*cursor && *cursor != entry)
        cursor = &(*cursor)->next;
    if (*cursor)
        *cursor = entry->next;
    pthread_mutex_unlock(&protected_textures_lock);
}

typedef struct {
    EAGLContext *context;
    CVOpenGLESTextureCacheRef cache;
    CVOpenGLESTextureRef texture;
    ProtectedTexture protected_texture;
    bool sync_checked;
    bool sync_supported;
} TextureView;

typedef struct {
    SDL_Window *window;
    GLuint framebuffer;
    GLuint color;
    GLuint depth;
} PreparedAttachment;

typedef struct {
    CVPixelBufferRef pixels;
    TextureView producer;
    TextureView consumer;
    bool direct_exclusive;
    bool direct_readable;
    PreparedAttachment prepared_attachment;
} PresentSurface;

static bool surface_allows_texture_access(const PresentSurface *surface, bool producer) {
    return !surface->direct_exclusive || (!producer && surface->direct_readable);
}

// True permits a producer view once the normal recycle synchronization has
// completed. A direct front stays read-only even after its native lease ends.
bool touchhle_ios_surface_allows_producer_view(const void *ptr) {
    const PresentSurface *surface = ptr;
    return surface && surface_allows_texture_access(surface, true);
}

static EAGLRenderingAPI surface_api(bool producer) {
    return producer ? kEAGLRenderingAPIOpenGLES2 : kEAGLRenderingAPIOpenGLES1;
}

static bool has_extension(const char *extensions, const char *name) {
    const size_t length = strlen(name);
    if (!extensions)
        return false;
    for (const char *token = extensions; (token = strstr(token, name)); token += length) {
        if ((token == extensions || token[-1] == ' ') &&
            (token[length] == ' ' || token[length] == '\0'))
            return true;
    }
    return false;
}

static bool has_apple_sync(const char *extensions) {
    return has_extension(extensions, "GL_APPLE_sync");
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
    ProtectedTexture protected_texture;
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
    protect_texture(&pending->protected_texture, context, CVOpenGLESTextureGetName(pending->texture));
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
    CFRelease(pending->texture);
    unprotect_texture(&pending->protected_texture);
    [pending->context release];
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

bool touchhle_ios_station_probe_identity(uintptr_t *context, uintptr_t *sharegroup) {
    EAGLContext *current = EAGLContext.currentContext;
    if (gl_context_untrusted || current == nil || current.API != kEAGLRenderingAPIOpenGLES2 ||
        SDL_GL_GetCurrentContext() != (void *)current || current.sharegroup == nil)
        return false;
    *context = (uintptr_t)current;
    *sharegroup = (uintptr_t)current.sharegroup;
    return true;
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
    unprotect_texture(&view->protected_texture);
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
        // A direct slot has exactly one writer for its lifetime. A caller
        // cannot recycle a published front or import an unsealed producer.
        if (!surface_allows_texture_access(surface, producer)) {
            *status_out = kCVReturnInvalidArgument;
            return 0;
        }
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
        protect_texture(&view->protected_texture, context, texture);
        return texture;
    }
}

enum {
    PROBE_OK = 1,
    PROBE_CONTEXT,
    PROBE_TEXTURE,
    PROBE_DEPTH,
    PROBE_FRAMEBUFFER,
    PROBE_COLOR,
    PROBE_NO_OES_FBO,
    PROBE_WRONG_SOURCE_CONTEXT,
};

typedef struct {
    uint32_t status;
    uint32_t framebuffer_status;
    uint32_t gl_error;
    int32_t texture_status;
    uint8_t rgba[4];
} RenderabilityPhase;

typedef struct {
    RenderabilityPhase producer;
    RenderabilityPhase consumer;
    int32_t depth_bits;
    int32_t depth_width;
    int32_t depth_height;
    uint32_t restore_status;
    uint32_t prior_context_verified;
} RenderabilityProof;

typedef struct {
    void (*gen)(GLsizei, GLuint *);
    void (*bind)(GLenum, GLuint);
    void (*attach)(GLenum, GLenum, GLenum, GLuint, GLint);
    GLenum (*status)(GLenum);
    void (*remove)(GLsizei, const GLuint *);
} FramebufferFunctions;

// GLES1 entry points use OES suffixes. Both private contexts use the same
// numeric framebuffer constants, and neither samples a game texture.
static FramebufferFunctions renderability_fbo_functions(bool producer) {
    if (producer) {
        return (FramebufferFunctions){
            glGenFramebuffers, glBindFramebuffer, glFramebufferTexture2D,
            glCheckFramebufferStatus, glDeleteFramebuffers,
        };
    }
    return (FramebufferFunctions){
        dlsym(RTLD_DEFAULT, "glGenFramebuffersOES"),
        dlsym(RTLD_DEFAULT, "glBindFramebufferOES"),
        dlsym(RTLD_DEFAULT, "glFramebufferTexture2DOES"),
        dlsym(RTLD_DEFAULT, "glCheckFramebufferStatusOES"),
        dlsym(RTLD_DEFAULT, "glDeleteFramebuffersOES"),
    };
}

static const uint8_t renderability_color[4] = {19, 103, 213, 255};

static bool renderability_color_matches(const uint8_t rgba[4]) {
    for (unsigned i = 0; i < 4; i++)
        if (abs((int)rgba[i] - renderability_color[i]) > 1)
            return false;
    return true;
}

static void renderability_readback(PresentSurface *surface, bool producer, GLsizei width,
                                   GLsizei height, RenderabilityProof *proof) {
    RenderabilityPhase *result = producer ? &proof->producer : &proof->consumer;
    FramebufferFunctions fbo = renderability_fbo_functions(producer);
    if (!fbo.gen || !fbo.bind || !fbo.attach || !fbo.status || !fbo.remove) {
        result->status = PROBE_NO_OES_FBO;
        return;
    }

    GLuint texture = touchhle_ios_surface_texture(surface, producer, &result->texture_status);
    if (!texture) {
        result->status = PROBE_TEXTURE;
        result->gl_error = glGetError();
        return;
    }
    GLuint framebuffer = 0, depth = 0;
    fbo.gen(1, &framebuffer);
    if (framebuffer) {
        fbo.bind(GL_FRAMEBUFFER, framebuffer);
        fbo.attach(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, texture, 0);
        if (producer) {
            glGenRenderbuffers(1, &depth);
            glBindRenderbuffer(GL_RENDERBUFFER, depth);
            // GL_DEPTH_COMPONENT24_OES.
            glRenderbufferStorage(GL_RENDERBUFFER, 0x81a6, width, height);
            glGetRenderbufferParameteriv(GL_RENDERBUFFER, GL_RENDERBUFFER_DEPTH_SIZE, &proof->depth_bits);
            glGetRenderbufferParameteriv(GL_RENDERBUFFER, GL_RENDERBUFFER_WIDTH, &proof->depth_width);
            glGetRenderbufferParameteriv(GL_RENDERBUFFER, GL_RENDERBUFFER_HEIGHT, &proof->depth_height);
            glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_DEPTH_ATTACHMENT, GL_RENDERBUFFER, depth);
        }
        result->framebuffer_status = fbo.status(GL_FRAMEBUFFER);
    }
    result->gl_error = glGetError();
    if (producer && (proof->depth_bits != 24 || proof->depth_width != width ||
                     proof->depth_height != height)) {
        result->status = PROBE_DEPTH;
    } else if (result->framebuffer_status != GL_FRAMEBUFFER_COMPLETE ||
               result->gl_error != GL_NO_ERROR) {
        result->status = PROBE_FRAMEBUFFER;
    } else {
        if (producer) {
            glDisable(GL_SCISSOR_TEST);
            glDisable(GL_DITHER);
            glColorMask(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
            glClearColor(renderability_color[0] / 255.0f, renderability_color[1] / 255.0f,
                         renderability_color[2] / 255.0f, 1.0f);
            glClear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);
            // One-off diagnostic sync before a different sharegroup reads.
            glFinish();
        }
        glReadPixels(width / 2, height / 2, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, result->rgba);
        result->gl_error = glGetError();
        bool color_ok = renderability_color_matches(result->rgba) &&
            (producer || memcmp(result->rgba, proof->producer.rgba, 4) == 0);
        result->status = color_ok && result->gl_error == GL_NO_ERROR ? PROBE_OK : PROBE_COLOR;
    }
    if (framebuffer)
        fbo.remove(1, &framebuffer);
    if (depth)
        glDeleteRenderbuffers(1, &depth);
    release_view(producer ? &surface->producer : &surface->consumer);
}

static bool prior_context_matches(EAGLContext *context, SDL_Window *window) {
    return EAGLContext.currentContext == context && SDL_GL_GetCurrentContext() == (void *)context &&
        SDL_GL_GetCurrentWindow() == window && !gl_context_untrusted;
}

static void renderability_phase(PresentSurface *surface, bool producer, GLsizei width,
                                GLsizei height, RenderabilityProof *proof) {
    RenderabilityPhase *result = producer ? &proof->producer : &proof->consumer;
    EAGLContext *temporary = [[EAGLContext alloc] initWithAPI:surface_api(producer)];
    EAGLContext *previous = nil;
    if (!temporary || !enter_context(temporary, &previous)) {
        result->status = PROBE_CONTEXT;
    } else {
        renderability_readback(surface, producer, width, height, proof);
        uint32_t restore = leave_context(temporary, previous);
        if (restore)
            proof->restore_status = restore;
    }
    [temporary release];
}

void touchhle_ios_surface_renderability_probe(GLsizei width, GLsizei height, RenderabilityProof *proof) {
    *proof = (RenderabilityProof){0};
    EAGLContext *prior = EAGLContext.currentContext;
    SDL_Window *window = SDL_GL_GetCurrentWindow();
    if (!touchhle_ios_surface_async_foreground() || !prior || prior.API != kEAGLRenderingAPIOpenGLES2 ||
        !window || !prior_context_matches(prior, window)) {
        proof->producer.status = PROBE_WRONG_SOURCE_CONTEXT;
        return;
    }
    [prior retain];
    PresentSurface *surface = touchhle_ios_surface_create(width, height);
    if (!surface) {
        proof->producer.status = PROBE_TEXTURE;
    } else {
        renderability_phase(surface, true, width, height, proof);
        if (proof->producer.status == PROBE_OK && prior_context_matches(prior, window))
            renderability_phase(surface, false, width, height, proof);
        touchhle_ios_surface_release(surface);
    }
    proof->prior_context_verified = prior_context_matches(prior, window);
    if (!proof->prior_context_verified) {
        gl_context_untrusted = true;
        proof->restore_status = DS_CONTEXT_UNTRUSTED;
    }
    [prior release];
}

typedef struct {
    uint32_t status;
    uint32_t source_fbo;
    uint32_t destination_fbo;
    uint32_t gl_error;
    uint32_t restore_status;
    uint32_t prior_context_verified;
    uint8_t lower_rgba[4];
    uint8_t upper_rgba[4];
} CopybackProof;

// A separate context in the producer's sharegroup cannot overwrite guest
// texture units, vertex attrib pointers, FBO bindings or the guest GL error
// queue. The destination is the real RGBA8 renderbuffer, not a readback buffer.
static GLuint copyback_compile(GLenum stage, const GLchar *source) {
    GLuint shader = glCreateShader(stage);
    if (!shader)
        return 0;
    glShaderSource(shader, 1, &source, NULL);
    glCompileShader(shader);
    GLint compiled = 0;
    glGetShaderiv(shader, GL_COMPILE_STATUS, &compiled);
    if (compiled)
        return shader;
    glDeleteShader(shader);
    return 0;
}

static bool copyback_renderbuffer(GLuint source, GLuint destination,
                                  GLsizei width, GLsizei height, CopybackProof *proof) {
    const GLchar *vertex =
        "attribute vec2 pos; varying highp vec2 uv;"
        "void main(){ uv=pos*0.5+0.5; gl_Position=vec4(pos,0.0,1.0); }";
    const GLchar *fragment =
        "precision highp float; varying highp vec2 uv; uniform sampler2D color;"
        "void main(){ gl_FragColor=texture2D(color,uv); }";
    GLuint vs = copyback_compile(GL_VERTEX_SHADER, vertex);
    GLuint fs = copyback_compile(GL_FRAGMENT_SHADER, fragment);
    GLuint program = 0, vbo = 0, fbo = 0;
    GLint linked = 0;
    bool copied = false;
    if (vs && fs) {
        program = glCreateProgram();
        if (program) {
            glAttachShader(program, vs);
            glAttachShader(program, fs);
            glBindAttribLocation(program, 0, "pos");
            glLinkProgram(program);
            glGetProgramiv(program, GL_LINK_STATUS, &linked);
        }
    }
    if (linked) {
        glGenFramebuffers(1, &fbo);
        glGenBuffers(1, &vbo);
    }
    if (fbo && vbo && glIsTexture(source) && glIsRenderbuffer(destination)) {
        glBindFramebuffer(GL_FRAMEBUFFER, fbo);
        glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0,
                                  GL_RENDERBUFFER, destination);
        proof->destination_fbo = glCheckFramebufferStatus(GL_FRAMEBUFFER);
        if (proof->destination_fbo == GL_FRAMEBUFFER_COMPLETE) {
            static const GLfloat positions[] = {-1.0f,-1.0f, 1.0f,-1.0f, -1.0f,1.0f, 1.0f,1.0f};
            glViewport(0, 0, width, height);
            glDisable(GL_DITHER);
            glDisable(GL_BLEND);
            glUseProgram(program);
            glUniform1i(glGetUniformLocation(program, "color"), 0);
            glActiveTexture(GL_TEXTURE0);
            glBindTexture(GL_TEXTURE_2D, source);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
            glBindBuffer(GL_ARRAY_BUFFER, vbo);
            glBufferData(GL_ARRAY_BUFFER, sizeof(positions), positions, GL_STATIC_DRAW);
            glVertexAttribPointer(0, 2, GL_FLOAT, GL_FALSE, 0, NULL);
            glEnableVertexAttribArray(0);
            glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
            // Consumers of the shared renderbuffer must not race pending writes.
            glFinish();
            copied = true;
        }
    }
    proof->gl_error = glGetError();
    if (vbo) glDeleteBuffers(1, &vbo);
    if (fbo) glDeleteFramebuffers(1, &fbo);
    if (program) glDeleteProgram(program);
    if (vs) glDeleteShader(vs);
    if (fs) glDeleteShader(fs);
    return copied && proof->gl_error == GL_NO_ERROR;
}

static void copyback_restore_scope(EAGLContext *context, EAGLContext *previous,
                                   CopybackProof *proof) {
    uint32_t restore = leave_context(context, previous);
    if (restore)
        proof->restore_status = restore;
}

// A memory-independent fixture: first render an asymmetric pattern directly
// into IOSurface with D24. Then restore through a separate GLES2 sharegroup
// context and read the old renderbuffer from its original producer context.
void touchhle_ios_surface_copyback_probe(GLsizei width, GLsizei height, CopybackProof *proof) {
    *proof = (CopybackProof){0};
    EAGLContext *prior = EAGLContext.currentContext;
    SDL_Window *window = SDL_GL_GetCurrentWindow();
    if (!touchhle_ios_surface_async_foreground() || !prior || prior.API != kEAGLRenderingAPIOpenGLES2 ||
        !window || !prior_context_matches(prior, window)) {
        proof->status = PROBE_WRONG_SOURCE_CONTEXT;
        return;
    }
    [prior retain];
    PresentSurface *surface = touchhle_ios_surface_create(width, height);
    EAGLContext *producer = [[EAGLContext alloc] initWithAPI:kEAGLRenderingAPIOpenGLES2];
    EAGLContext *previous = nil;
    GLuint fbo = 0, destination = 0, depth = 0;
    GLuint source = 0;
    if (!surface || !producer || !enter_context(producer, &previous)) {
        proof->status = surface ? PROBE_CONTEXT : PROBE_TEXTURE;
    } else {
        int32_t texture_status = 0;
        source = touchhle_ios_surface_texture(surface, true, &texture_status);
        glGenFramebuffers(1, &fbo);
        glGenRenderbuffers(1, &destination);
        glGenRenderbuffers(1, &depth);
        if (source && fbo && destination && depth) {
            glBindRenderbuffer(GL_RENDERBUFFER, destination);
            glRenderbufferStorage(GL_RENDERBUFFER, 0x8058, width, height); // RGBA8_OES
            glBindRenderbuffer(GL_RENDERBUFFER, depth);
            glRenderbufferStorage(GL_RENDERBUFFER, 0x81a6, width, height); // DEPTH_COMPONENT24_OES
            glBindFramebuffer(GL_FRAMEBUFFER, fbo);
            glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, source, 0);
            glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_DEPTH_ATTACHMENT, GL_RENDERBUFFER, depth);
            proof->source_fbo = glCheckFramebufferStatus(GL_FRAMEBUFFER);
            proof->gl_error = glGetError();
            if (proof->source_fbo == GL_FRAMEBUFFER_COMPLETE && proof->gl_error == GL_NO_ERROR) {
                glDisable(GL_DITHER);
                glClearColor(19 / 255.0f, 103 / 255.0f, 213 / 255.0f, 1.0f);
                glClear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);
                glEnable(GL_SCISSOR_TEST);
                glScissor(0, height / 2, width, height - height / 2);
                glClearColor(191 / 255.0f, 31 / 255.0f, 59 / 255.0f, 127 / 255.0f);
                glClear(GL_COLOR_BUFFER_BIT);
                glDisable(GL_SCISSOR_TEST);
                glFinish();
                proof->gl_error = glGetError();
            }
        }
        if (proof->source_fbo != GL_FRAMEBUFFER_COMPLETE || proof->gl_error != GL_NO_ERROR)
            proof->status = PROBE_FRAMEBUFFER;
        copyback_restore_scope(producer, previous, proof);
    }

    if (!proof->status && prior_context_matches(prior, window)) {
        EAGLContext *restorer = [[EAGLContext alloc] initWithAPI:kEAGLRenderingAPIOpenGLES2
                                                    sharegroup:producer.sharegroup];
        if (!restorer || !enter_context(restorer, &previous)) {
            proof->status = PROBE_CONTEXT;
        } else {
            if (!copyback_renderbuffer(source, destination, width, height, proof))
                proof->status = PROBE_FRAMEBUFFER;
            copyback_restore_scope(restorer, previous, proof);
        }
        [restorer release];
    }

    if (fbo && prior_context_matches(prior, window)) {
        if (!enter_context(producer, &previous)) {
            proof->status = PROBE_CONTEXT;
        } else {
            if (!proof->status) {
                glBindFramebuffer(GL_FRAMEBUFFER, fbo);
                glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0,
                                          GL_RENDERBUFFER, destination);
                proof->destination_fbo = glCheckFramebufferStatus(GL_FRAMEBUFFER);
                static const uint8_t upper_expected[4] = {191,31,59,127};
                if (proof->destination_fbo == GL_FRAMEBUFFER_COMPLETE) {
                    glReadPixels(width / 2, height / 4, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE,
                                 proof->lower_rgba);
                    glReadPixels(width / 2, 3 * height / 4, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE,
                                 proof->upper_rgba);
                }
                proof->gl_error = glGetError();
                proof->status = proof->destination_fbo == GL_FRAMEBUFFER_COMPLETE &&
                    proof->gl_error == GL_NO_ERROR &&
                    memcmp(proof->lower_rgba, renderability_color, 4) == 0 &&
                    memcmp(proof->upper_rgba, upper_expected, 4) == 0 ? PROBE_OK : PROBE_COLOR;
            }
            glDeleteFramebuffers(1, &fbo);
            if (destination) glDeleteRenderbuffers(1, &destination);
            if (depth) glDeleteRenderbuffers(1, &depth);
            copyback_restore_scope(producer, previous, proof);
        }
    }
    if (surface)
        touchhle_ios_surface_release(surface);
    [producer release];
    proof->prior_context_verified = prior_context_matches(prior, window);
    if (!proof->prior_context_verified) {
        gl_context_untrusted = true;
        proof->restore_status = DS_CONTEXT_UNTRUSTED;
    }
    [prior release];
}

typedef struct {
    GLint type;
    GLint name;
} AttachmentIdentity;

typedef struct {
    GLint framebuffer;
    GLint read_framebuffer;
    GLint renderbuffer;
    GLint active_texture;
    GLint texture;
    bool separate_read;
} DrawableBindings;

typedef struct {
    uint32_t status;
    uint32_t original_fbo_status;
    uint32_t attached_fbo_status;
    uint32_t restored_fbo_status;
    uint32_t depth_renderbuffer;
    int32_t color_format;
    int32_t depth_bits;
    uint32_t attachment_restored;
    uint32_t bindings_restored;
    uint32_t prior_context_verified;
} AttachmentProof;

static AttachmentIdentity attachment_identity(GLenum attachment) {
    AttachmentIdentity identity = {0};
    glGetFramebufferAttachmentParameteriv(GL_FRAMEBUFFER, attachment,
                                          GL_FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE, &identity.type);
    if (identity.type != GL_NONE) {
        glGetFramebufferAttachmentParameteriv(GL_FRAMEBUFFER, attachment,
                                              GL_FRAMEBUFFER_ATTACHMENT_OBJECT_NAME, &identity.name);
    }
    return identity;
}

static bool attachment_matches(GLenum attachment, GLint type, GLuint name) {
    AttachmentIdentity identity = attachment_identity(attachment);
    return identity.type == type && identity.name == (GLint)name;
}

static DrawableBindings drawable_bindings(bool separate_read) {
    DrawableBindings bindings = {.separate_read = separate_read};
    glGetIntegerv(GL_FRAMEBUFFER_BINDING, &bindings.framebuffer);
    bindings.read_framebuffer = bindings.framebuffer;
    if (separate_read)
        glGetIntegerv(GL_READ_FRAMEBUFFER_BINDING_APPLE, &bindings.read_framebuffer);
    glGetIntegerv(GL_RENDERBUFFER_BINDING, &bindings.renderbuffer);
    glGetIntegerv(GL_ACTIVE_TEXTURE, &bindings.active_texture);
    glGetIntegerv(GL_TEXTURE_BINDING_2D, &bindings.texture);
    return bindings;
}

static bool same_drawable_bindings(DrawableBindings old, DrawableBindings current) {
    return old.framebuffer == current.framebuffer &&
        old.read_framebuffer == current.read_framebuffer &&
        old.renderbuffer == current.renderbuffer &&
        old.active_texture == current.active_texture &&
        old.texture == current.texture;
}

static bool renderbuffer_dimensions(GLsizei width, GLsizei height) {
    GLint w = 0, h = 0;
    glGetRenderbufferParameteriv(GL_RENDERBUFFER, GL_RENDERBUFFER_WIDTH, &w);
    glGetRenderbufferParameteriv(GL_RENDERBUFFER, GL_RENDERBUFFER_HEIGHT, &h);
    return w == width && h == height;
}

static bool direct_storage_compatible(GLuint color, GLuint depth, GLsizei width, GLsizei height,
                                      DrawableBindings bindings, AttachmentProof *proof) {
    glBindRenderbuffer(GL_RENDERBUFFER, color);
    glGetRenderbufferParameteriv(GL_RENDERBUFFER, GL_RENDERBUFFER_INTERNAL_FORMAT, &proof->color_format);
    bool color_size = renderbuffer_dimensions(width, height);
    glBindRenderbuffer(GL_RENDERBUFFER, depth);
    glGetRenderbufferParameteriv(GL_RENDERBUFFER, GL_RENDERBUFFER_DEPTH_SIZE, &proof->depth_bits);
    bool depth_size = renderbuffer_dimensions(width, height);
    glBindRenderbuffer(GL_RENDERBUFFER, (GLuint)bindings.renderbuffer);
    return color_size && depth_size && proof->color_format == GL_RGBA8_OES
        && proof->depth_bits > 0;
}

static bool direct_single_sample(GLuint color, GLuint depth, DrawableBindings bindings) {
    if (!bindings.separate_read)
        return true;
    GLint color_samples = 0, depth_samples = 0;
    glBindRenderbuffer(GL_RENDERBUFFER, color);
    glGetRenderbufferParameteriv(GL_RENDERBUFFER, GL_RENDERBUFFER_SAMPLES_APPLE, &color_samples);
    glBindRenderbuffer(GL_RENDERBUFFER, depth);
    glGetRenderbufferParameteriv(GL_RENDERBUFFER, GL_RENDERBUFFER_SAMPLES_APPLE, &depth_samples);
    glBindRenderbuffer(GL_RENDERBUFFER, (GLuint)bindings.renderbuffer);
    return color_samples <= 1 && depth_samples <= 1;
}

static bool full_color_clear_state(void) {
    GLboolean mask[4] = {0};
    glGetBooleanv(GL_COLOR_WRITEMASK, mask);
    return mask[0] && mask[1] && mask[2] && mask[3] && !glIsEnabled(GL_SCISSOR_TEST);
}

static bool full_color_clear_mask(GLbitfield mask) {
    const GLbitfield valid = GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT | GL_STENCIL_BUFFER_BIT;
    return (mask & GL_COLOR_BUFFER_BIT) && !(mask & ~valid);
}

static bool direct_drawable_layout(GLuint color, GLsizei width, GLsizei height,
                                   DrawableBindings bindings, AttachmentProof *proof) {
    AttachmentIdentity depth = attachment_identity(GL_DEPTH_ATTACHMENT);
    if (!attachment_matches(GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, color) ||
        depth.type != GL_RENDERBUFFER || !depth.name || !full_color_clear_state())
        return false;

    proof->depth_renderbuffer = (GLuint)depth.name;
    return direct_storage_compatible(color, proof->depth_renderbuffer, width, height, bindings, proof);
}

// An idle attachment transaction. No guest draw or GPU copy is issued until
// the original color is reattached, so ordinary rendering sees the same data.
// A future live trial must preserve new pixels before this restoration step.
void touchhle_ios_surface_attachment_probe(GLuint framebuffer, GLuint color,
                                           GLsizei width, GLsizei height, AttachmentProof *proof,
                                           void **retained_surface) {
    *proof = (AttachmentProof){.status = PROBE_WRONG_SOURCE_CONTEXT};
    if (retained_surface)
        *retained_surface = NULL;
    EAGLContext *context = EAGLContext.currentContext;
    SDL_Window *window = SDL_GL_GetCurrentWindow();
    if (!touchhle_ios_surface_async_foreground() || !context ||
        context.API != kEAGLRenderingAPIOpenGLES2 || !window ||
        !prior_context_matches(context, window) || !framebuffer || !color)
        return;
    GLint maximum = 0;
    glGetIntegerv(GL_MAX_TEXTURE_SIZE, &maximum);
    if (width <= 0 || height <= 0 || width > maximum || height > maximum) {
        proof->status = PROBE_TEXTURE;
        return;
    }

    proof->prior_context_verified = true;
    const char *extensions = (const char *)glGetString(GL_EXTENSIONS);
    DrawableBindings before = drawable_bindings(has_extension(extensions, "GL_APPLE_framebuffer_multisample"));
    if (before.framebuffer != (GLint)framebuffer || before.read_framebuffer != (GLint)framebuffer)
        return;
    proof->original_fbo_status = glCheckFramebufferStatus(GL_FRAMEBUFFER);
    if (proof->original_fbo_status != GL_FRAMEBUFFER_COMPLETE)
        return;
    if (!direct_drawable_layout(color, width, height, before, proof) ||
        !direct_single_sample(color, proof->depth_renderbuffer, before)) {
        proof->prior_context_verified = prior_context_matches(context, window);
        proof->bindings_restored = proof->prior_context_verified &&
            same_drawable_bindings(before, drawable_bindings(before.separate_read));
        if (proof->bindings_restored) {
            proof->status = PROBE_DEPTH;
        } else {
            gl_context_untrusted = true;
            proof->status = DS_CONTEXT_UNTRUSTED;
        }
        return;
    }

    PresentSurface *surface = touchhle_ios_surface_create(width, height);
    int32_t texture_status = 0;
    GLuint texture = surface && prior_context_matches(context, window)
        ? touchhle_ios_surface_texture(surface, true, &texture_status) : 0;
    bool attached_complete = false;
    bool install_safe = prior_context_matches(context, window) &&
        same_drawable_bindings(before, drawable_bindings(before.separate_read));
    if (install_safe && texture) {
        glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, texture, 0);
        proof->attached_fbo_status = glCheckFramebufferStatus(GL_FRAMEBUFFER);
        attached_complete = proof->attached_fbo_status == GL_FRAMEBUFFER_COMPLETE &&
            attachment_matches(GL_COLOR_ATTACHMENT0, GL_TEXTURE, texture) &&
            attachment_matches(GL_DEPTH_ATTACHMENT, GL_RENDERBUFFER, proof->depth_renderbuffer);

        glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, color);
        proof->restored_fbo_status = glCheckFramebufferStatus(GL_FRAMEBUFFER);
    }
    if (surface && !retained_surface)
        touchhle_ios_surface_release(surface);

    proof->prior_context_verified = prior_context_matches(context, window);
    if (proof->prior_context_verified) {
        proof->bindings_restored = same_drawable_bindings(before, drawable_bindings(before.separate_read));
        if (proof->bindings_restored) {
            proof->attachment_restored = attachment_matches(GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, color) &&
                attachment_matches(GL_DEPTH_ATTACHMENT, GL_RENDERBUFFER, proof->depth_renderbuffer);
        }
    }
    if (!proof->prior_context_verified || !proof->bindings_restored || !proof->attachment_restored ||
        (install_safe && texture && proof->restored_fbo_status != GL_FRAMEBUFFER_COMPLETE)) {
        gl_context_untrusted = true;
        proof->status = DS_CONTEXT_UNTRUSTED;
    } else if (!texture) {
        proof->status = PROBE_TEXTURE;
    } else {
        proof->status = attached_complete ? PROBE_OK : PROBE_FRAMEBUFFER;
    }
    // Transfer the private slot only after the original attachments,
    // bindings and context have been verified.
    if (retained_surface) {
        if (proof->status == PROBE_OK) {
            surface->prepared_attachment = (PreparedAttachment){
                .window = window, .framebuffer = framebuffer, .color = color,
                .depth = proof->depth_renderbuffer,
            };
            *retained_surface = surface;
        } else if (surface) {
            touchhle_ios_surface_release(surface);
        }
    }
}

enum {
    // A foreground retry is required before the caller may issue any more GL.
    DS_DIRECT_DEFERRED = 0xD503,
    DS_DIRECT_BUSY = 0xD504,
};

// Only the UI thread owns this one-frame transaction. A successful begin
// consumes the guest's first full clear. End must precede any possible alias,
// storage, read/draw binding or EAGL current-context change.
typedef struct {
    EAGLContext *producer;
    EAGLContext *restorer;
    EAGLContext *consumer;
    SDL_Window *window;
    CVPixelBufferRef pixels;
    CVOpenGLESTextureRef texture_ref;
    GLuint framebuffer;
    GLuint color;
    GLuint depth;
    GLuint texture;
    GLsizei width;
    GLsizei height;
    uint64_t generation;
    uint64_t frame;
    bool separate_read;
    // The original attachment is back, but its color remains stale while
    // the completed IOSurface is held for read-only use by the compositor.
    bool sealed;
} DirectFrame;

static DirectFrame direct_frame;

bool touchhle_ios_surface_direct_frame_current(void) {
    return touchhle_ios_surface_async_foreground() && direct_frame.producer && !direct_frame.sealed &&
        prior_context_matches(direct_frame.producer, direct_frame.window);
}

bool touchhle_ios_surface_sealed_owner_current(void) {
    return touchhle_ios_surface_async_foreground() && direct_frame.producer && direct_frame.sealed &&
        prior_context_matches(direct_frame.producer, direct_frame.window);
}

static bool texture_deletion_conflicts(const uint8_t *names, size_t count, EAGLSharegroup *group,
                                       GLuint stencil, const ProtectedTexture *list) {
    for (size_t i = 0; i < count; ++i) {
        GLuint name;
        // The guest's name buffer may not be naturally aligned.
        memcpy(&name, names + i * sizeof(name), sizeof(name));
        if (!name)
            continue;
        if (name == stencil)
            return true;
        for (const ProtectedTexture *entry = list; entry; entry = entry->next) {
            if (entry->group == group && entry->name == name)
                return true;
        }
    }
    return false;
}

bool touchhle_ios_surface_direct_can_delete_textures(const uint8_t *names, size_t count) {
    if (gl_context_untrusted ||
        !(touchhle_ios_surface_direct_frame_current() || touchhle_ios_surface_sealed_owner_current()))
        return false;
    if (!count)
        return true;
    EAGLSharegroup *group = direct_frame.producer.sharegroup;
    GLint framebuffer = 0;
    glGetIntegerv(GL_FRAMEBUFFER_BINDING, &framebuffer);
    if (!group || (GLuint)framebuffer != direct_frame.framebuffer)
        return false;
    AttachmentIdentity stencil = attachment_identity(GL_STENCIL_ATTACHMENT);
    GLuint stencil_texture = stencil.type == GL_TEXTURE ? (GLuint)stencil.name : 0;
    pthread_mutex_lock(&protected_textures_lock);
    bool conflicts = texture_deletion_conflicts(names, count, group, stencil_texture, protected_textures);
    pthread_mutex_unlock(&protected_textures_lock);
    return !conflicts;
}

static uint32_t direct_fail_closed(void) {
    // Keep the attachment and its storage alive. It may be the only complete
    // copy of the frame, and showing the old renderbuffer would be incorrect.
    gl_context_untrusted = true;
    return DS_CONTEXT_UNTRUSTED;
}

static bool direct_bindings_match(EAGLContext *context, SDL_Window *window,
                                   DrawableBindings expected) {
    return prior_context_matches(context, window) &&
        same_drawable_bindings(expected, drawable_bindings(expected.separate_read));
}

static bool restore_direct_color(GLuint color, GLuint depth, EAGLContext *context,
                                 SDL_Window *window, DrawableBindings bindings) {
    if (!direct_bindings_match(context, window, bindings))
        return false;
    glFramebufferRenderbuffer(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, color);
    return glCheckFramebufferStatus(GL_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE &&
        attachment_matches(GL_COLOR_ATTACHMENT0, GL_RENDERBUFFER, color) &&
        attachment_matches(GL_DEPTH_ATTACHMENT, GL_RENDERBUFFER, depth) &&
        direct_bindings_match(context, window, bindings);
}

uint32_t touchhle_ios_surface_direct_frame_begin(void *ptr, GLuint framebuffer, GLuint color,
                                                 GLsizei width, GLsizei height, uint64_t generation,
                                                 uint64_t frame, GLbitfield clear_mask,
                                                 bool require_prepared_texture,
                                                 bool completed_consumer) {
    if (!touchhle_ios_surface_async_foreground())
        return PROBE_WRONG_SOURCE_CONTEXT;
    if (gl_context_untrusted)
        return DS_CONTEXT_UNTRUSTED;
    if (direct_frame.producer)
        return DS_DIRECT_BUSY;
    EAGLContext *producer = EAGLContext.currentContext;
    SDL_Window *window = SDL_GL_GetCurrentWindow();
    if (!producer || producer.API != kEAGLRenderingAPIOpenGLES2 || !window ||
        !prior_context_matches(producer, window) || !framebuffer || !color ||
        width <= 0 || height <= 0 || !generation ||
        !full_color_clear_mask(clear_mask))
        return PROBE_WRONG_SOURCE_CONTEXT;
    PresentSurface *surface = ptr;
    // The normal entry accepts an unpublished slot. The rollover path may
    // also pass a retired slot whose GLES1 commands have already finished.
    if (!surface ||
        CVPixelBufferGetWidth(surface->pixels) != (size_t)width ||
        CVPixelBufferGetHeight(surface->pixels) != (size_t)height)
        return PROBE_TEXTURE;
    if (completed_consumer) {
        if (!require_prepared_texture || !surface->direct_exclusive ||
            !surface->direct_readable || !surface->consumer.texture)
            return PROBE_TEXTURE;
    } else if (surface->direct_exclusive || surface->direct_readable || surface->consumer.texture) {
        return PROBE_TEXTURE;
    }

    PreparedAttachment prepared = surface->prepared_attachment;
    if (require_prepared_texture) {
        surface->prepared_attachment = (PreparedAttachment){0};
        if (prepared.window != window || prepared.framebuffer != framebuffer ||
            prepared.color != color || !prepared.depth ||
            surface->producer.context != producer || !surface->producer.texture)
            return PROBE_TEXTURE;
    } else if (surface->producer.texture || prepared.window) {
        return PROBE_TEXTURE;
    }
    const char *extensions = (const char *)glGetString(GL_EXTENSIONS);
    DrawableBindings before = drawable_bindings(has_extension(extensions, "GL_APPLE_framebuffer_multisample"));
    if (before.framebuffer != (GLint)framebuffer || before.read_framebuffer != (GLint)framebuffer ||
        glCheckFramebufferStatus(GL_FRAMEBUFFER) != GL_FRAMEBUFFER_COMPLETE)
        return PROBE_FRAMEBUFFER;
    AttachmentProof proof = {0};
    bool compatible = direct_drawable_layout(color, width, height, before, &proof);
    if (!direct_bindings_match(producer, window, before))
        return direct_fail_closed();
    if (!compatible || (require_prepared_texture && proof.depth_renderbuffer != prepared.depth))
        return PROBE_DEPTH;
    EAGLContext *restorer = [[EAGLContext alloc] initWithAPI:kEAGLRenderingAPIOpenGLES2
                                                sharegroup:producer.sharegroup];
    if (!direct_bindings_match(producer, window, before)) {
        [restorer release];
        return direct_fail_closed();
    }
    if (!restorer)
        return PROBE_CONTEXT;

    int32_t texture_status = 0;
    GLuint texture = completed_consumer ? CVOpenGLESTextureGetName(surface->producer.texture)
        : touchhle_ios_surface_texture(surface, true, &texture_status);
    if (!direct_bindings_match(producer, window, before)) {
        [restorer release];
        return direct_fail_closed();
    }
    if (!texture) {
        [restorer release];
        return PROBE_TEXTURE;
    }

    glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, texture, 0);
    if (glCheckFramebufferStatus(GL_FRAMEBUFFER) != GL_FRAMEBUFFER_COMPLETE ||
        !attachment_matches(GL_COLOR_ATTACHMENT0, GL_TEXTURE, texture) ||
        !attachment_matches(GL_DEPTH_ATTACHMENT, GL_RENDERBUFFER, proof.depth_renderbuffer)) {
        // We have not drawn, so the original contents are still authoritative.
        bool restored = restore_direct_color(color, proof.depth_renderbuffer, producer, window, before);
        [restorer release];
        return restored ? PROBE_FRAMEBUFFER : direct_fail_closed();
    }
    if (!direct_bindings_match(producer, window, before)) {
        [restorer release];
        return direct_fail_closed();
    }

    direct_frame = (DirectFrame){
        .producer = [producer retain], .restorer = restorer, .window = window,
        .pixels = CVPixelBufferRetain(surface->pixels),
        .texture_ref = (CVOpenGLESTextureRef)CFRetain(surface->producer.texture),
        .framebuffer = framebuffer, .color = color, .depth = proof.depth_renderbuffer,
        .texture = texture, .width = width, .height = height,
        .generation = generation, .frame = frame, .separate_read = before.separate_read,
    };
    surface->direct_exclusive = true;
    surface->direct_readable = false;
    // Deliver exactly the guest operation while the temporary color attachment
    // is installed. This also establishes its contents before returning.
    glClear(clear_mask);
    return PROBE_OK;
}

static uint32_t direct_frame_lookup(uint64_t generation, uint64_t frame, DirectFrame **out) {
    if (gl_context_untrusted)
        return DS_CONTEXT_UNTRUSTED;
    if (!touchhle_ios_surface_async_foreground())
        return DS_DIRECT_DEFERRED;
    if (!direct_frame.producer)
        return PROBE_WRONG_SOURCE_CONTEXT;
    if (direct_frame.generation != generation || direct_frame.frame != frame ||
        !prior_context_matches(direct_frame.producer, direct_frame.window))
        return direct_fail_closed();
    *out = &direct_frame;
    return PROBE_OK;
}

static bool direct_frame_layout(DirectFrame *active, DrawableBindings *bindings, GLenum *status) {
    DrawableBindings before = drawable_bindings(active->separate_read);
    GLint expected_type = active->sealed ? GL_RENDERBUFFER : GL_TEXTURE;
    GLuint expected_color = active->sealed ? active->color : active->texture;
    if (before.framebuffer != (GLint)active->framebuffer ||
        before.read_framebuffer != (GLint)active->framebuffer ||
        !attachment_matches(GL_COLOR_ATTACHMENT0, expected_type, expected_color) ||
        !attachment_matches(GL_DEPTH_ATTACHMENT, GL_RENDERBUFFER, active->depth))
        return false;
    *status = glCheckFramebufferStatus(GL_FRAMEBUFFER);
    AttachmentProof layout = {0};
    if (*status != GL_FRAMEBUFFER_COMPLETE ||
        !direct_storage_compatible(active->color, active->depth, active->width, active->height,
                                   before, &layout) ||
        !direct_bindings_match(active->producer, active->window, before))
        return false;
    *bindings = before;
    return true;
}

static bool direct_frame_owns_surface(const DirectFrame *active, const PresentSurface *surface) {
    return surface && active->pixels == surface->pixels &&
        active->producer == surface->producer.context &&
        active->texture_ref == surface->producer.texture;
}

static void direct_frame_release(DirectFrame *active) {
    [active->consumer release];
    [active->restorer release];
    [active->producer release];
    CFRelease(active->texture_ref);
    CVPixelBufferRelease(active->pixels);
    *active = (DirectFrame){0};
}

static uint64_t monotonic_elapsed_us(const struct timespec *start, const struct timespec *end) {
    // Reserve UINT64_MAX for an unavailable sample, including a bad clock.
    if (start->tv_sec < 0 || end->tv_sec < start->tv_sec)
        return UINT64_MAX;
    uint64_t seconds = (uint64_t)(end->tv_sec - start->tv_sec);
    long nanos = end->tv_nsec - start->tv_nsec;
    if (nanos < 0) {
        if (!seconds)
            return UINT64_MAX;
        seconds--;
        nanos += 1000000000;
    }
    uint64_t fraction = (uint64_t)nanos / 1000;
    if (seconds > (UINT64_MAX - 1 - fraction) / 1000000)
        return UINT64_MAX;
    return seconds * 1000000 + fraction;
}

// No color copy takes place here. Finish is the synchronous ordering baseline
// and can include earlier queued draw work. A future async producer slot can
// become readable only after its fence signals. The caller must bypass the
// stale old color buffer until a safe exit below succeeds.
uint32_t touchhle_ios_surface_direct_frame_seal(void *ptr, uint64_t generation, uint64_t frame,
                                                 uint32_t *producer_finishes,
                                                 uint64_t *producer_finish_us) {
    *producer_finishes = 0;
    if (producer_finish_us)
        *producer_finish_us = UINT64_MAX;
    DirectFrame *active = NULL;
    uint32_t result = direct_frame_lookup(generation, frame, &active);
    if (result != PROBE_OK)
        return result;
    PresentSurface *surface = ptr;
    if (!direct_frame_owns_surface(active, surface))
        return PROBE_TEXTURE;
    if (active->sealed)
        return PROBE_OK;
    DrawableBindings before;
    GLenum fbo_status;
    if (!direct_frame_layout(active, &before, &fbo_status))
        return direct_fail_closed();

    struct timespec finish_start;
    bool started = producer_finish_us && clock_gettime(CLOCK_MONOTONIC, &finish_start) == 0;
    glFinish();
    if (producer_finish_us) {
        struct timespec finish_end;
        if (clock_gettime(CLOCK_MONOTONIC, &finish_end) == 0 && started)
            *producer_finish_us = monotonic_elapsed_us(&finish_start, &finish_end);
    }
    *producer_finishes = 1;
    if (!restore_direct_color(active->color, active->depth, active->producer, active->window, before))
        return direct_fail_closed();
    active->sealed = true;
    surface->direct_readable = true;
    return PROBE_OK;
}

// Open the same pixel buffer for read-only composition. Until seal finishes
// this bridge never exposes the slot to GLES1.
GLuint touchhle_ios_surface_direct_frame_consumer_texture(void *ptr, uint64_t generation,
                                                           uint64_t frame, int32_t *cv_status) {
    *cv_status = kCVReturnInvalidArgument;
    if (!touchhle_ios_surface_async_foreground() || gl_context_untrusted || !direct_frame.sealed ||
        direct_frame.generation != generation || direct_frame.frame != frame ||
        !direct_frame_owns_surface(&direct_frame, ptr))
        return 0;
    EAGLContext *consumer = EAGLContext.currentContext;
    SDL_Window *window = SDL_GL_GetCurrentWindow();
    if (!consumer || consumer.API != kEAGLRenderingAPIOpenGLES1 || window != direct_frame.window ||
        !prior_context_matches(consumer, window))
        return 0;
    if (!direct_frame.consumer) {
        direct_frame.consumer = [consumer retain];
    } else if (direct_frame.consumer != consumer) {
        return 0;
    }
    return touchhle_ios_surface_texture(ptr, false, cv_status);
}

// The SDL compositor leaves its context selected. Only the consumer recorded
// by the lease may hand control back to the exact original producer.
uint32_t touchhle_ios_surface_direct_frame_return_to_producer(uint64_t generation, uint64_t frame) {
    if (gl_context_untrusted)
        return DS_CONTEXT_UNTRUSTED;
    if (!touchhle_ios_surface_async_foreground())
        return DS_DIRECT_DEFERRED;
    DirectFrame *active = &direct_frame;
    if (!active->sealed || active->generation != generation || active->frame != frame)
        return direct_fail_closed();
    if (prior_context_matches(active->producer, active->window))
        return PROBE_OK;
    if (!active->consumer || !prior_context_matches(active->consumer, active->window) ||
        SDL_GL_MakeCurrent(active->window, (void *)active->producer) != 0 ||
        !prior_context_matches(active->producer, active->window))
        return direct_fail_closed();
    return PROBE_OK;
}

// A valid full clear replaces all stale original color. This path consumes
// that clear without a reverse copy. A partial clear must take finish first.
uint32_t touchhle_ios_surface_direct_frame_clear_sealed(uint64_t generation, uint64_t frame,
                                                        GLbitfield clear_mask) {
    DirectFrame *active = NULL;
    uint32_t result = direct_frame_lookup(generation, frame, &active);
    if (result != PROBE_OK)
        return result;
    if (!active->sealed || !full_color_clear_mask(clear_mask) || !full_color_clear_state())
        return PROBE_DEPTH;
    DrawableBindings before;
    GLenum fbo_status;
    if (!direct_frame_layout(active, &before, &fbo_status))
        return direct_fail_closed();
    glClear(clear_mask);
    direct_frame_release(active);
    return PROBE_OK;
}

uint32_t touchhle_ios_surface_direct_frame_roll(void *next, uint64_t generation,
                                                uint64_t frame, uint64_t next_frame,
                                                GLbitfield clear_mask, bool recycle,
                                                uint64_t *consumer_finish_us) {
    *consumer_finish_us = UINT64_MAX;
    DirectFrame *active = NULL;
    uint32_t result = direct_frame_lookup(generation, frame, &active);
    if (result != PROBE_OK)
        return result;
    if (!active->sealed || frame == UINT64_MAX || next_frame != frame + 1 ||
        !full_color_clear_mask(clear_mask) || !full_color_clear_state())
        return PROBE_DEPTH;
    DrawableBindings before;
    GLenum fbo_status;
    if (!direct_frame_layout(active, &before, &fbo_status))
        return direct_fail_closed();

    if (recycle) {
        PresentSurface *surface = next;
        if (!surface || direct_frame_owns_surface(active, surface) ||
            !surface->direct_readable || !surface->direct_exclusive ||
            !surface->consumer.texture || !surface->consumer.context ||
            surface->consumer.context != active->consumer ||
            surface->producer.context != active->producer || !surface->producer.texture ||
            surface->prepared_attachment.window)
            return PROBE_TEXTURE;
        // Rust has proved the pool is the only remaining owner before
        // lending this slot. Complete the earlier GLES1 reads in their owning
        // context before the same image becomes a GLES2 attachment again.
        struct timespec started, ended;
        bool clock_started = clock_gettime(CLOCK_MONOTONIC, &started) == 0;
        bool finished = touchhle_ios_surface_finish_previous_consumer(surface);
        if (clock_started && clock_gettime(CLOCK_MONOTONIC, &ended) == 0)
            *consumer_finish_us = monotonic_elapsed_us(&started, &ended);
        if (!direct_bindings_match(active->producer, active->window, before))
            return direct_fail_closed();
        if (!finished)
            return PROBE_CONTEXT;
        surface->prepared_attachment = (PreparedAttachment){
            .window = active->window, .framebuffer = active->framebuffer,
            .color = active->color, .depth = active->depth,
        };
    }

    // The original color attachment is present but stale. Keep the old
    // lease until begin has installed the fresh attachment and consumed the
    // single guest clear. Its recoverable rejects leave the original bound.
    DirectFrame old = *active;
    *active = (DirectFrame){0};
    result = touchhle_ios_surface_direct_frame_begin(next, old.framebuffer, old.color,
        old.width, old.height, generation, next_frame, clear_mask, true, recycle);
    if (result != PROBE_OK) {
        *active = old;
        return result;
    }
    direct_frame_release(&old);
    return PROBE_OK;
}

uint32_t touchhle_ios_surface_direct_frame_finish(uint64_t generation, uint64_t frame,
                                                  CopybackProof *proof) {
    *proof = (CopybackProof){0};
    DirectFrame *active = NULL;
    uint32_t result = direct_frame_lookup(generation, frame, &active);
    if (result != PROBE_OK)
        return result;
    DrawableBindings before;
    if (!direct_frame_layout(active, &before, &proof->source_fbo))
        return direct_fail_closed();

    if (!active->sealed)
        glFinish();
    EAGLContext *previous = nil;
    if (!enter_context(active->restorer, &previous))
        return direct_fail_closed();
    bool copied = copyback_renderbuffer(active->texture, active->color, active->width,
                                       active->height, proof);
    copyback_restore_scope(active->restorer, previous, proof);
    proof->prior_context_verified = direct_bindings_match(active->producer, active->window, before);
    if (!copied || !proof->prior_context_verified ||
        (!active->sealed && !restore_direct_color(active->color, active->depth, active->producer,
                                                   active->window, before)))
        return direct_fail_closed();

    direct_frame_release(active);
    proof->status = PROBE_OK;
    return PROBE_OK;
}
