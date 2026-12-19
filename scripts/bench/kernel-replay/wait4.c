/* Linux runner: get each child's exit status, wall time and maximum RSS.
 * Kernel output goes to stderr; the JSON records go to stdout. */
#define _DEFAULT_SOURCE
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

int main(int argc, char **argv) {
    for (int first = 1; first < argc;) {
        int end = first + 1;
        while (end < argc && strcmp(argv[end], "--") != 0)
            ++end;
        if (end < argc)
            argv[end] = NULL;
        struct timespec start, finish;
        if (clock_gettime(CLOCK_MONOTONIC, &start) != 0)
            return 125;
        pid_t child = fork();
        if (child == 0) {
            if (dup2(STDERR_FILENO, STDOUT_FILENO) < 0)
                _exit(125);
            execv(argv[first], argv + first);
            perror("execv");
            _exit(127);
        }
        if (child < 0)
            return 125;
        struct rusage usage;
        int status;
        pid_t waited;
        do {
            waited = wait4(child, &status, 0, &usage);
        } while (waited < 0 && errno == EINTR);
        if (waited < 0 || clock_gettime(CLOCK_MONOTONIC, &finish) != 0)
            return 125;
        int code = WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
        double wall = (finish.tv_sec - start.tv_sec) +
                      (finish.tv_nsec - start.tv_nsec) / 1e9;
        printf("{\"exit\":%d,\"rss_kib\":%ld,\"wall_s\":%.6f}\n",
               code, usage.ru_maxrss, wall);
        fflush(stdout);
        if (code != 0)
            return code;
        first = end + 1;
    }
    return argc > 1 ? 0 : 125;
}
