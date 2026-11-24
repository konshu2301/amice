/*
 * amice_toplevel.c - Foreign Toplevel Inspector & Controller for amice
 *
 * Speaks zwlr_foreign_toplevel_manager_v1 (v3) and wl_output directly over
 * the active Wayland socket, outputting structured JSON and dispatching
 * minimize / unminimize / maximize / unmaximize / restore / fullscreen /
 * focus / close actions with zero state ambiguity.
 */

#define _POSIX_C_SOURCE 200809L
#include <ctype.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>
#include <wayland-client.h>

#include "wlr-foreign-toplevel-management-unstable-v1-client-protocol.h"

struct output_info {
    uint32_t name;
    struct wl_output *wl_output;
    int32_t width;
    int32_t height;
    struct wl_list link;
};

struct toplevel_item {
    int id;
    struct zwlr_foreign_toplevel_handle_v1 *handle;
    char *app_id;
    char *title;
    bool maximized;
    bool minimized;
    bool activated;
    bool fullscreen;
    bool closed;
    struct zwlr_foreign_toplevel_handle_v1 *parent_handle;
    struct wl_list link;
};

struct app_state {
    struct wl_display *display;
    struct wl_registry *registry;
    struct wl_seat *seat;
    struct zwlr_foreign_toplevel_manager_v1 *manager;
    struct wl_list toplevels;
    struct wl_list outputs;
    int next_id;
};

static char *xstrdup(const char *s) {
    if (!s) return strdup("");
    char *d = strdup(s);
    return d ? d : strdup("");
}

static bool contains_ci(const char *haystack, const char *needle) {
    if (!needle || !*needle) return true;
    if (!haystack || !*haystack) return false;
    size_t nlen = strlen(needle);
    for (const char *p = haystack; *p; p++) {
        size_t i = 0;
        while (i < nlen && p[i] &&
               tolower((unsigned char)p[i]) == tolower((unsigned char)needle[i])) {
            i++;
        }
        if (i == nlen) return true;
    }
    return false;
}

static void print_json_str(const char *s) {
    putchar('"');
    if (s) {
        for (const unsigned char *p = (const unsigned char *)s; *p; p++) {
            switch (*p) {
                case '"':  fputs("\\\"", stdout); break;
                case '\\': fputs("\\\\", stdout); break;
                case '\b': fputs("\\b", stdout); break;
                case '\f': fputs("\\f", stdout); break;
                case '\n': fputs("\\n", stdout); break;
                case '\r': fputs("\\r", stdout); break;
                case '\t': fputs("\\t", stdout); break;
                default:
                    if (*p < 0x20) {
                        printf("\\u%04x", *p);
                    } else {
                        putchar(*p);
                    }
                    break;
            }
        }
    }
    putchar('"');
}

/* --- wl_output listener --- */

static void output_geometry(void *data, struct wl_output *wl_output,
                            int32_t x, int32_t y, int32_t phys_w, int32_t phys_h,
                            int32_t subpixel, const char *make, const char *model,
                            int32_t transform) {
    (void)data; (void)wl_output; (void)x; (void)y; (void)phys_w; (void)phys_h;
    (void)subpixel; (void)make; (void)model; (void)transform;
}

static void output_mode(void *data, struct wl_output *wl_output,
                        uint32_t flags, int32_t width, int32_t height, int32_t refresh) {
    (void)wl_output; (void)refresh;
    struct output_info *out = data;
    if (flags & WL_OUTPUT_MODE_CURRENT) {
        out->width = width;
        out->height = height;
    }
}

static void output_done(void *data, struct wl_output *wl_output) {
    (void)data; (void)wl_output;
}

static void output_scale(void *data, struct wl_output *wl_output, int32_t factor) {
    (void)data; (void)wl_output; (void)factor;
}

static void output_name(void *data, struct wl_output *wl_output, const char *name) {
    (void)data; (void)wl_output; (void)name;
}

static void output_description(void *data, struct wl_output *wl_output, const char *desc) {
    (void)data; (void)wl_output; (void)desc;
}

static const struct wl_output_listener output_listener = {
    .geometry = output_geometry,
    .mode = output_mode,
    .done = output_done,
    .scale = output_scale,
    .name = output_name,
    .description = output_description,
};

/* --- toplevel handle listener --- */

static void toplevel_title(void *data, struct zwlr_foreign_toplevel_handle_v1 *handle,
                           const char *title) {
    (void)handle;
    struct toplevel_item *item = data;
    free(item->title);
    item->title = xstrdup(title);
}

static void toplevel_app_id(void *data, struct zwlr_foreign_toplevel_handle_v1 *handle,
                            const char *app_id) {
    (void)handle;
    struct toplevel_item *item = data;
    free(item->app_id);
    item->app_id = xstrdup(app_id);
}

static void toplevel_output_enter(void *data, struct zwlr_foreign_toplevel_handle_v1 *handle,
                                  struct wl_output *output) {
    (void)data; (void)handle; (void)output;
}

static void toplevel_output_leave(void *data, struct zwlr_foreign_toplevel_handle_v1 *handle,
                                  struct wl_output *output) {
    (void)data; (void)handle; (void)output;
}

static void toplevel_state(void *data, struct zwlr_foreign_toplevel_handle_v1 *handle,
                           struct wl_array *state) {
    (void)handle;
    struct toplevel_item *item = data;
    item->maximized = false;
    item->minimized = false;
    item->activated = false;
    item->fullscreen = false;

    uint32_t *entry;
    wl_array_for_each(entry, state) {
        switch (*entry) {
            case ZWLR_FOREIGN_TOPLEVEL_HANDLE_V1_STATE_MAXIMIZED:
                item->maximized = true;
                break;
            case ZWLR_FOREIGN_TOPLEVEL_HANDLE_V1_STATE_MINIMIZED:
                item->minimized = true;
                break;
            case ZWLR_FOREIGN_TOPLEVEL_HANDLE_V1_STATE_ACTIVATED:
                item->activated = true;
                break;
            case ZWLR_FOREIGN_TOPLEVEL_HANDLE_V1_STATE_FULLSCREEN:
                item->fullscreen = true;
                break;
        }
    }
}

static void toplevel_done(void *data, struct zwlr_foreign_toplevel_handle_v1 *handle) {
    (void)data; (void)handle;
}

static void toplevel_closed(void *data, struct zwlr_foreign_toplevel_handle_v1 *handle) {
    (void)handle;
    struct toplevel_item *item = data;
    item->closed = true;
}

static void toplevel_parent(void *data, struct zwlr_foreign_toplevel_handle_v1 *handle,
                            struct zwlr_foreign_toplevel_handle_v1 *parent) {
    (void)handle;
    struct toplevel_item *item = data;
    item->parent_handle = parent;
}

static const struct zwlr_foreign_toplevel_handle_v1_listener toplevel_listener = {
    .title = toplevel_title,
    .app_id = toplevel_app_id,
    .output_enter = toplevel_output_enter,
    .output_leave = toplevel_output_leave,
    .state = toplevel_state,
    .done = toplevel_done,
    .closed = toplevel_closed,
    .parent = toplevel_parent,
};

/* --- manager & registry listeners --- */

static void manager_toplevel(void *data, struct zwlr_foreign_toplevel_manager_v1 *mgr,
                             struct zwlr_foreign_toplevel_handle_v1 *handle) {
    (void)mgr;
    struct app_state *st = data;
    struct toplevel_item *item = calloc(1, sizeof(*item));
    if (!item) return;
    item->id = st->next_id++;
    item->handle = handle;
    item->app_id = strdup("");
    item->title = strdup("");
    wl_list_insert(st->toplevels.prev, &item->link);
    zwlr_foreign_toplevel_handle_v1_add_listener(handle, &toplevel_listener, item);
}

static void manager_finished(void *data, struct zwlr_foreign_toplevel_manager_v1 *mgr) {
    (void)data; (void)mgr;
}

static const struct zwlr_foreign_toplevel_manager_v1_listener manager_listener = {
    .toplevel = manager_toplevel,
    .finished = manager_finished,
};

static void registry_global(void *data, struct wl_registry *registry, uint32_t name,
                            const char *interface, uint32_t version) {
    struct app_state *st = data;
    if (strcmp(interface, zwlr_foreign_toplevel_manager_v1_interface.name) == 0) {
        uint32_t bind_ver = version < 3 ? version : 3;
        st->manager = wl_registry_bind(registry, name,
                                       &zwlr_foreign_toplevel_manager_v1_interface, bind_ver);
        zwlr_foreign_toplevel_manager_v1_add_listener(st->manager, &manager_listener, st);
    } else if (strcmp(interface, wl_seat_interface.name) == 0 && !st->seat) {
        uint32_t bind_ver = version < 5 ? version : 5;
        st->seat = wl_registry_bind(registry, name, &wl_seat_interface, bind_ver);
    } else if (strcmp(interface, wl_output_interface.name) == 0) {
        struct output_info *out = calloc(1, sizeof(*out));
        if (!out) return;
        uint32_t bind_ver = version < 4 ? version : 4;
        out->name = name;
        out->wl_output = wl_registry_bind(registry, name, &wl_output_interface, bind_ver);
        wl_list_insert(st->outputs.prev, &out->link);
        wl_output_add_listener(out->wl_output, &output_listener, out);
    }
}

static void registry_remove(void *data, struct wl_registry *registry, uint32_t name) {
    (void)data; (void)registry; (void)name;
}

static const struct wl_registry_listener registry_listener = {
    .global = registry_global,
    .global_remove = registry_remove,
};

static int find_parent_id(struct app_state *st, struct zwlr_foreign_toplevel_handle_v1 *ph) {
    if (!ph) return -1;
    struct toplevel_item *it;
    wl_list_for_each(it, &st->toplevels, link) {
        if (!it->closed && it->handle == ph) return it->id;
    }
    return -1;
}

static bool matches_selector(const struct toplevel_item *item, const char *selector) {
    if (!selector || !*selector) return item->activated;
    if (strcmp(selector, "all") == 0) return true;

    if (strncmp(selector, "id:", 3) == 0) {
        char *end = NULL;
        long target_id = strtol(selector + 3, &end, 10);
        return end && *end == '\0' && item->id == target_id;
    }
    if (strncmp(selector, "app_id:", 7) == 0) {
        return contains_ci(item->app_id, selector + 7);
    }
    if (strncmp(selector, "title:", 6) == 0) {
        return contains_ci(item->title, selector + 6);
    }

    char *end = NULL;
    long num_id = strtol(selector, &end, 10);
    if (end && *end == '\0' && item->id == num_id) return true;

    return contains_ci(item->app_id, selector) || contains_ci(item->title, selector);
}

static void print_snapshot(struct app_state *st, const char *action,
                           const int *affected_ids, int affected_count, bool ok, const char *err) {
    printf("{\"ok\":%s", ok ? "true" : "false");
    if (action) {
        fputs(",\"action\":", stdout);
        print_json_str(action);
    }
    if (err) {
        fputs(",\"error\":", stdout);
        print_json_str(err);
    }
    if (affected_ids) {
        fputs(",\"affected_ids\":[", stdout);
        for (int i = 0; i < affected_count; i++) {
            if (i > 0) putchar(',');
            printf("%d", affected_ids[i]);
        }
        putchar(']');
    }

    fputs(",\"outputs\":[", stdout);
    struct output_info *out;
    bool first_out = true;
    wl_list_for_each(out, &st->outputs, link) {
        if (!first_out) putchar(',');
        first_out = false;
        printf("{\"width\":%d,\"height\":%d}", out->width, out->height);
    }
    putchar(']');

    fputs(",\"windows\":[", stdout);
    struct toplevel_item *it;
    bool first_win = true;
    wl_list_for_each(it, &st->toplevels, link) {
        if (it->closed) continue;
        if (!first_win) putchar(',');
        first_win = false;
        int pid = find_parent_id(st, it->parent_handle);
        printf("{\"id\":%d,\"app_id\":", it->id);
        print_json_str(it->app_id);
        fputs(",\"title\":", stdout);
        print_json_str(it->title);
        printf(",\"maximized\":%s,\"minimized\":%s,\"activated\":%s,\"fullscreen\":%s,\"parent_id\":%d}",
               it->maximized ? "true" : "false",
               it->minimized ? "true" : "false",
               it->activated ? "true" : "false",
               it->fullscreen ? "true" : "false",
               pid);
    }
    puts("]}");
}

static int apply_action(struct app_state *st, const char *action, const char *selector) {
    bool is_min_all = (strcmp(action, "minimize_all") == 0 || strcmp(action, "minimize-all") == 0);
    const char *match_sel = is_min_all ? "all" : selector;

    int affected[256];
    int affected_count = 0;

    struct toplevel_item *it;
    wl_list_for_each(it, &st->toplevels, link) {
        if (it->closed) continue;
        if (!matches_selector(it, match_sel)) continue;

        if (strcmp(action, "minimize") == 0 || is_min_all) {
            zwlr_foreign_toplevel_handle_v1_set_minimized(it->handle);
        } else if (strcmp(action, "unminimize") == 0) {
            zwlr_foreign_toplevel_handle_v1_unset_minimized(it->handle);
            if (st->seat) zwlr_foreign_toplevel_handle_v1_activate(it->handle, st->seat);
        } else if (strcmp(action, "maximize") == 0) {
            zwlr_foreign_toplevel_handle_v1_unset_minimized(it->handle);
            zwlr_foreign_toplevel_handle_v1_set_maximized(it->handle);
            if (st->seat) zwlr_foreign_toplevel_handle_v1_activate(it->handle, st->seat);
        } else if (strcmp(action, "unmaximize") == 0) {
            zwlr_foreign_toplevel_handle_v1_unset_minimized(it->handle);
            zwlr_foreign_toplevel_handle_v1_unset_maximized(it->handle);
            if (st->seat) zwlr_foreign_toplevel_handle_v1_activate(it->handle, st->seat);
        } else if (strcmp(action, "restore") == 0) {
            zwlr_foreign_toplevel_handle_v1_unset_minimized(it->handle);
            zwlr_foreign_toplevel_handle_v1_unset_maximized(it->handle);
            zwlr_foreign_toplevel_handle_v1_unset_fullscreen(it->handle);
            if (st->seat) zwlr_foreign_toplevel_handle_v1_activate(it->handle, st->seat);
        } else if (strcmp(action, "fullscreen") == 0) {
            zwlr_foreign_toplevel_handle_v1_unset_minimized(it->handle);
            zwlr_foreign_toplevel_handle_v1_set_fullscreen(it->handle, NULL);
            if (st->seat) zwlr_foreign_toplevel_handle_v1_activate(it->handle, st->seat);
        } else if (strcmp(action, "unfullscreen") == 0) {
            zwlr_foreign_toplevel_handle_v1_unset_fullscreen(it->handle);
        } else if (strcmp(action, "focus") == 0 || strcmp(action, "activate") == 0) {
            zwlr_foreign_toplevel_handle_v1_unset_minimized(it->handle);
            if (st->seat) zwlr_foreign_toplevel_handle_v1_activate(it->handle, st->seat);
        } else if (strcmp(action, "close") == 0) {
            zwlr_foreign_toplevel_handle_v1_close(it->handle);
        } else {
            print_snapshot(st, action, NULL, 0, false, "Unknown action");
            return 2;
        }

        if (affected_count < 256) {
            affected[affected_count++] = it->id;
        }
        /* For single-target non-all actions (e.g. substring match), act on the first match */
        if (!is_min_all && (!match_sel || strcmp(match_sel, "all") != 0)) {
            break;
        }
    }

    if (affected_count == 0 && !is_min_all) {
        print_snapshot(st, action, affected, 0, false, "No matching window found");
        return 1;
    }

    wl_display_flush(st->display);
    wl_display_roundtrip(st->display);
    struct timespec ts = {.tv_sec = 0, .tv_nsec = 40000000L};
    nanosleep(&ts, NULL);
    wl_display_roundtrip(st->display);
    print_snapshot(st, action, affected, affected_count, true, NULL);
    return 0;
}

static void cleanup(struct app_state *st) {
    struct toplevel_item *it, *tmp_it;
    wl_list_for_each_safe(it, tmp_it, &st->toplevels, link) {
        wl_list_remove(&it->link);
        if (it->handle) zwlr_foreign_toplevel_handle_v1_destroy(it->handle);
        free(it->app_id);
        free(it->title);
        free(it);
    }
    struct output_info *out, *tmp_out;
    wl_list_for_each_safe(out, tmp_out, &st->outputs, link) {
        wl_list_remove(&out->link);
        if (out->wl_output) wl_output_destroy(out->wl_output);
        free(out);
    }
    if (st->manager) zwlr_foreign_toplevel_manager_v1_destroy(st->manager);
    if (st->seat) wl_seat_destroy(st->seat);
    if (st->registry) wl_registry_destroy(st->registry);
    if (st->display) wl_display_disconnect(st->display);
}

int main(int argc, char **argv) {
    const char *action = (argc >= 2) ? argv[1] : "list";
    const char *selector = (argc >= 3) ? argv[2] : "";

    struct app_state st = {0};
    wl_list_init(&st.toplevels);
    wl_list_init(&st.outputs);

    st.display = wl_display_connect(NULL);
    if (!st.display) {
        puts("{\"ok\":false,\"error\":\"Cannot connect to Wayland display\"}");
        return 1;
    }

    st.registry = wl_display_get_registry(st.display);
    wl_registry_add_listener(st.registry, &registry_listener, &st);
    wl_display_roundtrip(st.display);
    /* Second roundtrip receives initial toplevel metadata + output mode + done events */
    wl_display_roundtrip(st.display);

    if (!st.manager) {
        print_snapshot(&st, action, NULL, 0, false,
                       "Compositor does not expose zwlr_foreign_toplevel_manager_v1");
        cleanup(&st);
        return 1;
    }

    int rc = 0;
    if (strcmp(action, "list") == 0) {
        print_snapshot(&st, "list", NULL, 0, true, NULL);
    } else {
        rc = apply_action(&st, action, selector);
    }

    cleanup(&st);
    return rc;
}
