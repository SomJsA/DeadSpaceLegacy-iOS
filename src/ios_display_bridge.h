/* This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. */
#pragma once

#include <CoreGraphics/CGGeometry.h>
#include <stdint.h>

@class UIWindow;
@class UIWindowScene;

typedef struct {
    uint32_t version;
    uint32_t scene_available;
    uint32_t orientation;
    uint32_t generation;
    uint32_t display_id;
    uint32_t panel_width;
    uint32_t panel_height;
    uint32_t drawable_width;
    uint32_t drawable_height;
    uint32_t point_width;
    uint32_t point_height;
    float native_scale;
    float content_scale;
    float safe_top;
    float safe_left;
    float safe_bottom;
    float safe_right;
} TouchHLEDisplaySnapshot;

CGRect touchhle_ios_scene_bounds(UIWindowScene *scene);
int touchhle_ios_display_capture_play(UIWindow *window, TouchHLEDisplaySnapshot *out);
