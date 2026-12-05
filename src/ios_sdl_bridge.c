/* This Source Code Form is subject to the Mozilla Public License, v. 2.0. */
#include "SDL.h"
#include "SDL_syswm.h"

extern int touchhle_ios_activate_current_view(SDL_Window *window);

static int drawable_info(SDL_Window *window, SDL_SysWMinfo *info) {
    if (touchhle_ios_activate_current_view(window) != 0) return -1;
    SDL_VERSION(&info->version);
    if (!window || !SDL_GetWindowWMInfo(window, info)) return -1;
    if (info->subsystem != SDL_SYSWM_UIKIT)
        return SDL_SetError("Expected SDL UIKit window system");
    return 0;
}

int touchhle_ios_default_framebuffer(unsigned int *framebuffer) {
    SDL_SysWMinfo info;
    if (drawable_info(SDL_GL_GetCurrentWindow(), &info) != 0) return -1;
    *framebuffer = info.info.uikit.framebuffer;
    return 0;
}

int touchhle_ios_swap_window(SDL_Window *window) {
    SDL_SysWMinfo info;
    if (drawable_info(window, &info) != 0) return -1;
    typedef void (*GetInteger)(unsigned int, int *);
    typedef void (*BindRenderbuffer)(unsigned int, unsigned int);
    /* UIKit owns this view on the app thread. Its GL entry point addresses
       are process-wide, including when SDL switches the current EAGL profile. */
    static GetInteger get_integer;
    static BindRenderbuffer bind_renderbuffer;
    if (!get_integer)
        get_integer = (GetInteger)SDL_GL_GetProcAddress("glGetIntegerv");
    if (!bind_renderbuffer) {
        bind_renderbuffer = (BindRenderbuffer)SDL_GL_GetProcAddress("glBindRenderbufferOES");
        if (!bind_renderbuffer)
            bind_renderbuffer = (BindRenderbuffer)SDL_GL_GetProcAddress("glBindRenderbuffer");
    }
    if (!get_integer || !bind_renderbuffer)
        return SDL_SetError("UIKit renderbuffer functions unavailable");
    int old_renderbuffer = 0;
    get_integer(0x8ca7, &old_renderbuffer); /* GL_RENDERBUFFER_BINDING[_OES] */
    bind_renderbuffer(0x8d41, info.info.uikit.colorbuffer);
    SDL_GL_SwapWindow(window);
    bind_renderbuffer(0x8d41, (unsigned int)old_renderbuffer);
    return 0;
}

/* Sample the actual color storage of the active UIKit drawable after a swap. */
int touchhle_ios_trial_color_size(SDL_Window *window, int *width, int *height) {
    SDL_SysWMinfo info;
    SDL_VERSION(&info.version);
    if (SDL_GL_GetCurrentWindow() != window || !SDL_GetWindowWMInfo(window, &info) ||
        info.subsystem != SDL_SYSWM_UIKIT || !info.info.uikit.colorbuffer)
        return -1;

    typedef void (*GetInteger)(unsigned int, int *);
    typedef void (*BindRenderbuffer)(unsigned int, unsigned int);
    typedef void (*GetRenderbufferParam)(unsigned int, unsigned int, int *);
    GetInteger get_integer = (GetInteger)SDL_GL_GetProcAddress("glGetIntegerv");
    BindRenderbuffer bind = (BindRenderbuffer)SDL_GL_GetProcAddress("glBindRenderbufferOES");
    GetRenderbufferParam get_param =
        (GetRenderbufferParam)SDL_GL_GetProcAddress("glGetRenderbufferParameterivOES");
    if (!bind)
        bind = (BindRenderbuffer)SDL_GL_GetProcAddress("glBindRenderbuffer");
    if (!get_param)
        get_param = (GetRenderbufferParam)SDL_GL_GetProcAddress("glGetRenderbufferParameteriv");
    if (!get_integer || !bind || !get_param) return -1;

    int previous = 0;
    get_integer(0x8ca7, &previous); /* GL_RENDERBUFFER_BINDING */
    bind(0x8d41, info.info.uikit.colorbuffer);
    get_param(0x8d41, 0x8d42, width); /* GL_RENDERBUFFER_WIDTH */
    get_param(0x8d41, 0x8d43, height); /* GL_RENDERBUFFER_HEIGHT */
    bind(0x8d41, (unsigned int)previous);
    return *width > 0 && *height > 0 ? 0 : -1;
}
