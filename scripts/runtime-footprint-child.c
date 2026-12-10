// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT

/* Linux wait4 includes Python's memory when Python forks and execs a CLI.
 * Start the measured child from this small native image instead. FD 3 is a
 * private socket to the harness. The child waits for an acknowledgement so the
 * harness owns its process group before it can start a daemon or helper. */
#define _DEFAULT_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc < 2) return 1;
    pid_t child = fork();
    if (child < 0) return 1;
    if (child == 0) {
        char ack;
        if (setpgid(0, 0) < 0 || read(3, &ack, 1) != 1 || ack != '+') _exit(125);
        close(3);
        execv(argv[1], argv + 1);
        _exit(127);
    }

    /* The target never execs before the harness receives its PID. */
    signal(SIGPIPE, SIG_IGN);
    if (setpgid(child, child) < 0 || dprintf(3, "%ld\n", (long)child) < 0) {
        kill(child, SIGKILL);
    }
    struct rusage usage;
    int status;
    while (wait4(child, &status, 0, &usage) < 0) {
        if (errno != EINTR) return 1;
    }
    return dprintf(3, "%d %ld\n", status, usage.ru_maxrss) < 0 ? 1 : 0;
}
