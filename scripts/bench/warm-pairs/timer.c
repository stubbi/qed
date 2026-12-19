/* Wall time, CPU time and peak RSS of one command, measured by its parent inside the same
 * sandbox: timer RESULT STDOUT command [args...]. Writes one JSON object to RESULT. */
#define _DEFAULT_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static double secs(struct timeval t) { return t.tv_sec + t.tv_usec / 1e6; }

int main(int argc, char **argv) {
    if (argc < 4) return 125;
    struct timespec start, stop;
    if (clock_gettime(CLOCK_MONOTONIC, &start) != 0) return 125;
    pid_t child = fork();
    if (child == 0) {
        int out = open(argv[2], O_WRONLY | O_CREAT | O_TRUNC, 0644);
        if (out < 0 || dup2(out, STDOUT_FILENO) < 0 || dup2(out, STDERR_FILENO) < 0) _exit(125);
        close(out);
        execv(argv[3], argv + 3);
        perror("execv");
        _exit(127);
    }
    if (child < 0) return 125;
    struct rusage usage;
    int status;
    pid_t waited;
    do { waited = wait4(child, &status, 0, &usage); } while (waited < 0 && errno == EINTR);
    if (waited < 0 || clock_gettime(CLOCK_MONOTONIC, &stop) != 0) return 125;
    int code = WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
    double wall = (stop.tv_sec - start.tv_sec) + (stop.tv_nsec - start.tv_nsec) / 1e9;
    FILE *f = fopen(argv[1], "w");
    if (!f) return 125;
    fprintf(f, "{\"exit\":%d,\"wall_s\":%.6f,\"user_s\":%.6f,\"sys_s\":%.6f,\"rss_kib\":%ld}\n",
            code, wall, secs(usage.ru_utime), secs(usage.ru_stime), usage.ru_maxrss);
    fclose(f);
    return code;
}
