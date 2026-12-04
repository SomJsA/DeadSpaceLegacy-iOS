/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */
#import <Foundation/Foundation.h>
#import <CoreVideo/CoreVideo.h>
#import <OpenGLES/EAGL.h>
#import <OpenGLES/ES2/gl.h>
#import <OpenGLES/ES2/glext.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>

typedef struct {
    EAGLContext *context;
    CVOpenGLESTextureCacheRef cache;
    CVOpenGLESTextureRef texture;
} TextureView;

typedef struct {
    CVPixelBufferRef pixels;
    TextureView producer;
    TextureView consumer;
} PresentSurface;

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
        EAGLRenderingAPI required_api = producer ? kEAGLRenderingAPIOpenGLES2
                                                 : kEAGLRenderingAPIOpenGLES1;
        if (!context || context.API != required_api) {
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
