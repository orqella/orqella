#include <gtk/gtk.h>
#include <webkit2/webkit2.h>
#include <jsc/jsc.h>
#include <stdio.h>
#include <string.h>

typedef struct {
    WebKitWebView *view;
    char *result;
    int polling;
} Slot;

typedef struct {
    const char *data_dir;
    const char *out_file;
    int timeout_ms;
    int elapsed_ms;
    int count;
    Slot *slots;
    int finished;
} Probe;

static void write_all(Probe *probe) {
    if (probe->finished) return;
    for (int i = 0; i < probe->count; i++) if (!probe->slots[i].result) return;
    probe->finished = 1;
    g_autoptr(GString) out = g_string_new("[");
    for (int i = 0; i < probe->count; i++) {
        if (i) g_string_append_c(out, ',');
        g_string_append(out, probe->slots[i].result);
    }
    g_string_append_c(out, ']');
    g_file_set_contents(probe->out_file, out->str, -1, NULL);
    gtk_main_quit();
}

static void evaluate_cb(GObject *object, GAsyncResult *result, gpointer user_data) {
    Slot *slot = user_data;
    Probe *probe = g_object_get_data(object, "multi-probe");
    slot->polling = 0;
    g_autoptr(GError) error = NULL;
    JSCValue *value = webkit_web_view_evaluate_javascript_finish(WEBKIT_WEB_VIEW(object), result, &error);
    if (!error && value) {
        g_autofree char *text = jsc_value_to_string(value);
        if (text && text[0] && strcmp(text, "undefined") != 0 && strcmp(text, "null") != 0) {
            g_free(slot->result);
            slot->result = g_strdup(text);
            write_all(probe);
        }
    }
    if (value) g_object_unref(value);
}

static gboolean poll_all(gpointer user_data) {
    Probe *probe = user_data;
    if (probe->finished) return G_SOURCE_REMOVE;
    probe->elapsed_ms += 200;
    if (probe->elapsed_ms > probe->timeout_ms) {
        for (int i = 0; i < probe->count; i++) if (!probe->slots[i].result)
            probe->slots[i].result = g_strdup("{\"fatal\":\"probe timeout\"}");
        write_all(probe);
        return G_SOURCE_REMOVE;
    }
    for (int i = 0; i < probe->count; i++) {
        Slot *slot = &probe->slots[i];
        if (!slot->result && !slot->polling) {
            slot->polling = 1;
            webkit_web_view_evaluate_javascript(slot->view,
                "(function(){try{return typeof window.__probeResult==='string'?window.__probeResult:''}catch(e){return ''}})()",
                -1, NULL, NULL, NULL, evaluate_cb, slot);
        }
    }
    return G_SOURCE_CONTINUE;
}

static void load_changed(WebKitWebView *view, WebKitLoadEvent event, gpointer user_data) {
    (void)view; (void)user_data;
    if (event == WEBKIT_LOAD_FINISHED) {
        static gboolean scheduled = FALSE;
        if (!scheduled) {
            Probe *probe = g_object_get_data(G_OBJECT(view), "multi-probe");
            scheduled = TRUE;
            g_timeout_add(200, poll_all, probe);
        }
    }
}

static gboolean load_failed(WebKitWebView *view, WebKitLoadEvent event, const char *uri, GError *error, gpointer user_data) {
    (void)event;
    Slot *slot = user_data;
    Probe *probe = g_object_get_data(G_OBJECT(view), "multi-probe");
    fprintf(stderr, "load-failed %s: %s\n", uri, error ? error->message : "unknown");
    if (!slot->result) {
        g_autofree char *json = g_strdup_printf("{\"fatal\":\"load failed: %s\"}", error ? error->message : "unknown");
        slot->result = g_strdup(json);
        write_all(probe);
    }
    return TRUE;
}

int main(int argc, char **argv) {
    if (argc != 5) {
        fprintf(stderr, "usage: %s DATA_DIR OUT_FILE TIMEOUT_MS URLS(newline-separated)\n", argv[0]);
        return 2;
    }
    gtk_init(&argc, &argv);
    Probe *probe = g_new0(Probe, 1);
    probe->data_dir = argv[1];
    probe->out_file = argv[2];
    probe->timeout_ms = atoi(argv[3]);
    g_auto(GStrv) urls = g_strsplit(argv[4], "\n", -1);
    probe->count = g_strv_length(urls);
    probe->slots = g_new0(Slot, probe->count);

    g_autofree char *data_dir = g_build_filename(probe->data_dir, "data", NULL);
    g_autofree char *cache_dir = g_build_filename(probe->data_dir, "cache", NULL);
    g_mkdir_with_parents(data_dir, 0700);
    g_mkdir_with_parents(cache_dir, 0700);
    WebKitWebsiteDataManager *manager = webkit_website_data_manager_new(
        "base-data-directory", data_dir, "base-cache-directory", cache_dir,
        "local-storage-directory", data_dir, "indexeddb-directory", data_dir,
        "websql-directory", data_dir, NULL);
    WebKitWebContext *context = webkit_web_context_new_with_website_data_manager(manager);
    webkit_web_context_set_cache_model(context, WEBKIT_CACHE_MODEL_DOCUMENT_BROWSER);

    for (int i = 0; i < probe->count; i++) {
        GtkWidget *window = gtk_window_new(GTK_WINDOW_TOPLEVEL);
        WebKitWebView *view = WEBKIT_WEB_VIEW(webkit_web_view_new_with_context(context));
        probe->slots[i].view = view;
        g_object_set_data(G_OBJECT(view), "multi-probe", probe);
        gtk_container_add(GTK_CONTAINER(window), GTK_WIDGET(view));
        gtk_window_set_default_size(GTK_WINDOW(window), 1000, 750);
        g_signal_connect(view, "load-changed", G_CALLBACK(load_changed), probe);
        g_signal_connect(view, "load-failed", G_CALLBACK(load_failed), &probe->slots[i]);
        gtk_widget_show_all(window);
        webkit_web_view_load_uri(view, urls[i]);
    }
    g_object_unref(context);
    gtk_main();
    return 0;
}
