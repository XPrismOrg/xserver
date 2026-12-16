/* SPDX-License-Identifier: MIT
 *
 * Tests for the XPrism Platform Abstraction Layer (os/pal).
 */

/* Test relies on assert() */
#undef NDEBUG

#include <dix-config.h>

#include <assert.h>
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <signal.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <sys/stat.h>
#include <dirent.h>
#include <fnmatch.h>

#include "os/pal/pal.h"
#include "os/pal/backend.h"
#include "os/osdep.h"
#include "os/ospoll.h"
#include "tests-common.h"

static void
pal_platform_is_known(void)
{
    const char *name = pal_platform_name();
    assert(name && strcmp(name, "unknown") != 0);
#ifdef __linux__
    assert(strcmp(name, "linux") == 0);
    assert(strcmp(pal_platform_input_backend(), "libinput") == 0);
#endif
}

static void
check_grouping(const char *record, const char *engine, const char *app_id)
{
    char *e = (char *) 0x1, *a = (char *) 0x1;

    pal_process_parse_grouping(record, &e, &a);
    if (!engine) {
        assert(e == NULL && a == NULL);
        return;
    }
    if (!e || strcmp(e, engine) != 0 || !a || strcmp(a, app_id) != 0) {
        fprintf(stderr, "record %s: got %s/%s, want %s/%s\n", record,
                e ? e : "(null)", a ? a : "(null)", engine, app_id);
        assert(0);
    }
    free(e);
    free(a);
}

static void
pal_grouping_hints(void)
{
#ifdef __linux__
    /* cgroup v2, Flatpak */
    check_grouping("0::/user.slice/user-1000.slice/user@1000.service/app.slice/"
                   "app-flatpak-org.mozilla.firefox-12345.scope\n",
                   "flatpak", "org.mozilla.firefox");
    /* systemd escapes '-' in the app id */
    check_grouping("0::/user.slice/user-1000.slice/user@1000.service/app.slice/"
                   "app-flatpak-com.example.my\\x2dapp-7.scope\n",
                   "flatpak", "com.example.my-app");
    /* Snap, with and without a sub-cgroup below the scope */
    check_grouping("0::/user.slice/user-1000.slice/user@1000.service/app.slice/"
                   "snap.firefox.firefox-0b0b5d1e-7f0a-4a1e-9d0c-1f2e3d4c5b6a.scope\n",
                   "snap", "firefox");
    check_grouping("0::/user.slice/snap.spotify.spotify.1a2b3c.scope/sub\n",
                   "snap", "spotify");
    /* cgroup v1: several lines, the hint on a later one */
    check_grouping("12:pids:/user.slice/user-1000.slice\n"
                   "1:name=systemd:/user.slice/user-1000.slice/user@1000.service/"
                   "app-flatpak-org.gnome.Maps-99.scope\n",
                   "flatpak", "org.gnome.Maps");

    /* not a sandbox: plain session, a desktop launcher's scope */
    check_grouping("0::/user.slice/user-1000.slice/session-2.scope\n", NULL, NULL);
    check_grouping("0::/user.slice/user-1000.slice/user@1000.service/app.slice/"
                   "app-gnome-org.gnome.Terminal-4242.scope\n", NULL, NULL);
    /* malformed */
    check_grouping("0::/app.slice/app-flatpak-org.example.Foo.scope\n", NULL, NULL);
    check_grouping("0::/app.slice/app-flatpak--1.scope\n", NULL, NULL);
    check_grouping("0::/app.slice/app-flatpak-org.example.bad\\x00id-9.scope\n", NULL, NULL);
    check_grouping("0::/app.slice/app-flatpak-org.example.bad\\xQ9-9.scope\n", NULL, NULL);
    check_grouping("0::/app.slice/snap.firefox.firefox.service\n", NULL, NULL);
    check_grouping("garbage", NULL, NULL);
    check_grouping("", NULL, NULL);
    check_grouping(NULL, NULL, NULL);
#else
    /* other platforms have no grouping hint source yet */
    check_grouping("0::/app-flatpak-org.example.Foo-1.scope\n", NULL, NULL);
#endif
}

static void
pal_process_describes_peer(void)
{
    int sv[2];
    assert(socketpair(AF_UNIX, SOCK_STREAM, 0, sv) == 0);

    struct peer_identity id;
    if (peer_identity_query(sv[0], &id) != 0 || !(id.fields & PEER_ID_PID)) {
        printf("  (no peer pid on this platform, skipping)\n");
        close(sv[0]);
        close(sv[1]);
        return;
    }
    assert(id.pid == getpid());

    struct pal_process_info info;
    assert(pal_process_describe(&id, &info) == 0);
    /* the peer is this test program */
    assert(info.cmd_name && strstr(info.cmd_name, "tests"));
    /* tests don't run inside Flatpak or Snap */
    assert(info.sandbox_engine == NULL && info.sandbox_app_id == NULL);
    if (id.fields & PEER_ID_PIDFD)
        assert(info.pid_confirmed);

    pal_process_release(&info);
    assert(info.cmd_name == NULL && !info.pid_confirmed);

    /* no pid: nothing to describe */
    struct peer_identity empty;
    peer_identity_init(&empty);
    assert(pal_process_describe(&empty, &info) == -ESRCH);

    peer_identity_release(&id);
    close(sv[0]);
    close(sv[1]);
}

static void
pal_cmdline_of_processes(void)
{
    char *name = (char *) 0x1, *args = (char *) 0x1;

    /* this test program, started as ".../tests" */
    pal_process_cmdline(getpid(), &name, &args);
    assert(name && strstr(name, "tests"));
    free(name);
    free(args);

    /* only one of them */
    name = (char *) 0x1;
    pal_process_cmdline(getpid(), &name, NULL);
    assert(name && strstr(name, "tests"));
    free(name);

    /* no such process, no pid */
    name = args = (char *) 0x1;
    pal_process_cmdline(0x7ffffff0, &name, &args);
    assert(name == NULL && args == NULL);
    name = args = (char *) 0x1;
    pal_process_cmdline(0, &name, &args);
    assert(name == NULL && args == NULL);

    /* a child with known arguments */
    int pipefd[2];
    assert(pipe(pipefd) == 0);
    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        close(pipefd[1]);
        dup2(pipefd[0], 0);    /* "read x" blocks on the pipe */
        execl("/bin/sh", "/bin/sh", "-c", "read x", "xprism-arg", (char *) NULL);
        _exit(127);
    }
    close(pipefd[0]);
    /* wait until it has exec'ed: the name changes from "tests" */
    for (int i = 0; i < 200; i++) {
        pal_process_cmdline(child, &name, &args);
        if (name && !strstr(name, "tests"))
            break;
        free(name);
        free(args);
        name = args = NULL;
        usleep(10000);
    }
    assert(name && strcmp(name, "/bin/sh") == 0);
    assert(args && strcmp(args, "-c read x xprism-arg") == 0);
    free(name);
    free(args);
    close(pipefd[1]);       /* "read x" sees EOF and exits */
    kill(child, SIGTERM);
    waitpid(child, NULL, 0);

    /* a child without arguments: NULL, or a string that can be read */
    assert(pipe(pipefd) == 0);
    child = fork();
    assert(child >= 0);
    if (child == 0) {
        close(pipefd[1]);
        dup2(pipefd[0], 0);    /* cat waits for the pipe */
        execl("/bin/sh", "cat", (char *) NULL);
        _exit(127);
    }
    close(pipefd[0]);
    name = args = NULL;
    for (int i = 0; i < 200; i++) {
        pal_process_cmdline(child, &name, &args);
        if (name && strcmp(name, "cat") == 0)
            break;
        free(name);
        free(args);
        name = args = NULL;
        usleep(10000);
    }
    assert(name && strcmp(name, "cat") == 0);
    assert(!args || args[0] == '\0');
    free(name);
    free(args);
    close(pipefd[1]);
    kill(child, SIGTERM);
    waitpid(child, NULL, 0);
}

static void
pal_stub_modules_report_unsupported(void)
{
    /* until the real backend is written */
    assert(pal_restrict_self(PAL_RESTRICT_RUNNING) == 0);
}

/* ---- devices ---- */

#define MAX_SEEN 256

struct seen {
    int n, boot;
    char node[MAX_SEEN][64];
};

static void
record_device(const struct pal_device *d, void *data)
{
    struct seen *seen = data;
    struct stat st;

    assert(d->devnode && d->seat && *d->seat);
    /* the node is what it says it is */
    assert(stat(d->devnode, &st) == 0 && S_ISCHR(st.st_mode));
    assert(st.st_rdev == d->devnum);
    assert(seen->n < MAX_SEEN);
    snprintf(seen->node[seen->n++], sizeof(seen->node[0]), "%s", d->devnode);
    seen->boot += d->boot_display;
}

/* how many nodes in @p dir match @p pattern, without '-' or '.' */
static int
count_nodes(const char *dir, const char *pattern)
{
    DIR *d = opendir(dir);
    struct dirent *ent;
    int n = 0;

    if (!d)
        return 0;
    while ((ent = readdir(d))) {
        char path[sizeof(ent->d_name) + 64];
        struct stat st;

        /* d_name is up to 511 bytes on NetBSD */
        if (snprintf(path, sizeof(path), "%s/%s", dir, ent->d_name) >= (int) sizeof(path))
            continue;
        if (fnmatch(pattern, ent->d_name, 0) == 0 && !strpbrk(ent->d_name, ".-") &&
            stat(path, &st) == 0 && S_ISCHR(st.st_mode))
            n++;
    }
    closedir(d);
    return n;
}

static void
pal_devices_enumerate(void)
{
    struct seen gpus = { 0 }, inputs = { 0 };

    assert(pal_device_enumerate(PAL_DEVICE_GPU, record_device, &gpus) == 0);
    assert(pal_device_enumerate(PAL_DEVICE_INPUT, record_device, &inputs) == 0);
    assert(pal_device_enumerate((enum pal_device_class) 7, record_device, &gpus) == -EINVAL);
    assert(pal_device_enumerate(PAL_DEVICE_GPU, NULL, NULL) == -EINVAL);

    /* every DRM primary node and every input node, and nothing else
       (no connectors, render nodes or control nodes) */
    if (gpus.n != count_nodes("/dev/dri", "card[0-9]*")) {
        fprintf(stderr, "%d GPUs found, %d in /dev/dri\n", gpus.n,
                count_nodes("/dev/dri", "card[0-9]*"));
        assert(0);
    }
    int want = count_nodes("/dev/input", "event[0-9]*") +
        count_nodes("/dev", "wsmouse[0-9]*") + count_nodes("/dev", "wskbd[0-9]*");
    if (inputs.n != want) {
        fprintf(stderr, "%d input devices found, %d in /dev\n", inputs.n, want);
        assert(0);
    }
    for (int i = 0; i < gpus.n; i++)
        assert(strncmp(gpus.node[i], "/dev/dri/card", 13) == 0);
    /* the firmware used one display, if any */
    assert(gpus.boot <= 1 && inputs.boot == 0);
}

struct events {
    int added, removed;
    char node[64];
};

static void
event_added(const struct pal_device *d, void *data)
{
    struct events *ev = data;

    ev->added++;
    snprintf(ev->node, sizeof(ev->node), "%s", d->devnode);
}

static void
event_removed(const struct pal_device *d, void *data)
{
    struct events *ev = data;

    ev->removed++;
    snprintf(ev->node, sizeof(ev->node), "%s", d->devnode);
}

static void
pal_devices_monitor(void)
{
    struct pal_device_monitor *m = (struct pal_device_monitor *) 0x1;
    struct events ev = { 0 };

    if (strcmp(pal_platform_name(), "linux") != 0) {
        /* no hotplug notification in the portable backend yet */
        assert(pal_device_monitor_start(event_added, event_removed, &ev, &m) == -ENOTSUP);
        assert(m == NULL);
        return;
    }

    /* SetNotifyFd needs the server's poll set */
    if (!server_poll)
        server_poll = ospoll_create();
    assert(server_poll);
    int ret = pal_device_monitor_start(event_added, event_removed, &ev, &m);
    if (ret == -ENOTSUP) {
        assert(m == NULL);      /* built without udev */
        return;
    }
    assert(ret == 0 && m);

    /* Real devices through the event handling. No uevent is sent: that
       would make the running desktop's server probe them again. */
    struct seen inputs = { 0 };
    assert(pal_device_enumerate(PAL_DEVICE_INPUT, record_device, &inputs) == 0);
    if (inputs.n > 0) {
        char syspath[128];
        const char *sysname = strrchr(inputs.node[0], '/') + 1;

        snprintf(syspath, sizeof(syspath), "/sys/class/input/%s", sysname);
        assert(pal_backend_device_event(m, syspath, "add") == 1);
        assert(ev.added == 1 && ev.removed == 0 && strcmp(ev.node, inputs.node[0]) == 0);
        assert(pal_backend_device_event(m, syspath, "remove") == 1);
        assert(ev.added == 1 && ev.removed == 1);
        assert(pal_backend_device_event(m, syspath, "change") == 0);
        assert(ev.added == 1 && ev.removed == 1);
    }
    /* render nodes and connectors are not GPUs to the server */
    DIR *d = opendir("/sys/class/drm");
    struct dirent *ent;
    while (d && (ent = readdir(d))) {
        if (strncmp(ent->d_name, "renderD", 7) != 0 && !strchr(ent->d_name, '-'))
            continue;
        char syspath[sizeof(ent->d_name) + 32];
        if (snprintf(syspath, sizeof(syspath), "/sys/class/drm/%s", ent->d_name) >=
            (int) sizeof(syspath))
            continue;
        assert(pal_backend_device_event(m, syspath, "add") == 0);
    }
    if (d)
        closedir(d);
    assert(pal_backend_device_event(m, "/sys/class/drm/no-such-device", "add") == -ENOENT);
    assert(ev.added == 1 || inputs.n == 0);

    pal_device_monitor_stop(m);
}

/* ---- session ---- */

static int activated, deactivated;

static void session_activate(void *data) { (void) data; activated++; }
static void session_deactivate(void *data) { (void) data; deactivated++; }

static void
pal_session_noop_seat(void)
{
    static const struct pal_session_callbacks cb = {
        .activate = session_activate,
        .deactivate = session_deactivate,
    };
    struct pal_session *s = (struct pal_session *) 0x1;

    /* libseat opens devices itself: no seatd or logind session, and
       nothing a running desktop would notice */
    setenv("LIBSEAT_BACKEND", "noop", 1);
    if (!server_poll)
        server_poll = ospoll_create();
    assert(server_poll);

    int ret = pal_session_open(&cb, NULL, &s);
    if (ret == -ENOTSUP) {
        assert(s == NULL);      /* built without libseat */
        return;
    }
    assert(ret == 0 && s);
    /* seat events come in through the server's poll loop */
    int seat_fd = pal_backend_session_fd(s);
    assert(seat_fd >= 0 && ospoll_data(server_poll, seat_fd) != NULL);
    /* active now or soon */
    for (int i = 0; i < 50 && !activated; i++)
        ospoll_wait(server_poll, 100);
    assert(activated == 1 && deactivated == 0);
    assert(strcmp(pal_session_seat(s), "seat0") == 0);

    int id = -2;
    int fd = pal_session_open_device(s, "/dev/null", &id);
    assert(fd >= 0 && id >= 0);
    assert(write(fd, "x", 1) == 1);
    pal_session_close_device(s, id);
    assert(close(fd) == 0);     /* still ours to close */

    id = -2;
    assert(pal_session_open_device(s, "/nonexistent/device", &id) < 0 && id == -1);
    assert(pal_session_switch(s, 0) == -EINVAL);

    pal_session_close(s);
    assert(ospoll_data(server_poll, seat_fd) == NULL);
}

/* what seatd says over its socket: struct proto_header, then the body */
static void
fake_seatd_send(int fd, uint16_t opcode, const void *body, uint16_t size)
{
    uint16_t header[2] = { opcode, size };

    assert(write(fd, header, sizeof(header)) == sizeof(header));
    if (size)
        assert(write(fd, body, size) == size);
}

static _Noreturn void
fake_seatd(int listener)
{
    uint16_t header[2];
    struct { uint16_t len; char name[6]; } seat = { 6, "fake0" };
    int fd = accept(listener, NULL, NULL);

    if (fd < 0 || read(fd, header, sizeof(header)) != sizeof(header) || header[0] != 1)
        _exit(1);                                       /* CLIENT_OPEN_SEAT */
    fake_seatd_send(fd, (1 << 15) + 1, &seat, sizeof(seat));    /* SERVER_SEAT_OPENED */
    fake_seatd_send(fd, (1 << 15) + 6, NULL, 0);        /* SERVER_ENABLE_SEAT */
    usleep(200000);
    _exit(0);                                           /* and it's gone */
}

static void
pal_session_manager_goes_away(void)
{
    static const struct pal_session_callbacks cb = {
        .activate = session_activate,
        .deactivate = session_deactivate,
    };
    struct pal_session *s = NULL;
    struct sockaddr_un addr = { .sun_family = AF_UNIX };
    char dir[] = "/tmp/pal-seatd-XXXXXX";

    /* a seatd of our own, never the running desktop's */
    assert(mkdtemp(dir));
    snprintf(addr.sun_path, sizeof(addr.sun_path), "%s/sock", dir);
    int listener = socket(AF_UNIX, SOCK_STREAM, 0);
    assert(bind(listener, (struct sockaddr *) &addr, sizeof(addr)) == 0);
    assert(listen(listener, 1) == 0);
    setenv("LIBSEAT_BACKEND", "seatd", 1);
    setenv("SEATD_SOCK", addr.sun_path, 1);

    pid_t child = fork();
    assert(child >= 0);
    if (child == 0)
        fake_seatd(listener);
    close(listener);

    if (!server_poll)
        server_poll = ospoll_create();
    assert(server_poll);
    activated = deactivated = 0;
    int ret = pal_session_open(&cb, NULL, &s);
    unlink(addr.sun_path);
    rmdir(dir);
    if (ret == -ENOTSUP) {      /* built without libseat */
        kill(child, SIGKILL);
        waitpid(child, NULL, 0);
        return;
    }
    assert(ret == 0 && s);
    int seat_fd = pal_backend_session_fd(s);
    for (int i = 0; i < 50 && !deactivated; i++)
        ospoll_wait(server_poll, 100);
    assert(activated == 1 && deactivated == 1);
    /* the closed socket is always readable: watching it, the main loop would spin */
    assert(ospoll_data(server_poll, seat_fd) == NULL);
    assert(pal_backend_session_fd(s) == -1);
    int id;
    assert(pal_session_open_device(s, "/dev/null", &id) == -EACCES && id == -1);
    pal_session_close(s);
    waitpid(child, NULL, 0);
}

const testfunc_t*
pal_test(void)
{
    static const testfunc_t testfuncs[] = {
        pal_platform_is_known,
        pal_grouping_hints,
        pal_process_describes_peer,
        pal_cmdline_of_processes,
        pal_stub_modules_report_unsupported,
        pal_devices_enumerate,
        pal_devices_monitor,
        pal_session_noop_seat,
        pal_session_manager_goes_away,
        NULL,
    };

    return testfuncs;
}
