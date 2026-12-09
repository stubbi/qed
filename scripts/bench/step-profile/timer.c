/* A step's process wall time and RSS; the host measures the enforcing cgroup. */
#define _DEFAULT_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc < 3) return 125;
    struct timespec start, stop;
    if (clock_gettime(CLOCK_MONOTONIC, &start) != 0) return 125;
    pid_t child = fork();
    if (child == 0) {
        int out = open(argv[1], O_WRONLY | O_CREAT | O_TRUNC, 0644);
        if (out < 0 || dup2(out, STDOUT_FILENO) < 0) _exit(125);
        close(out);
        execv(argv[2], argv + 2);
        perror("execv");
        _exit(127);
    }
    if (child < 0) return 125;
    struct rusage usage;
    int status;
    pid_t waited;
    do { waited = wait4(child, &status, 0, &usage); }
    while (waited < 0 && errno == EINTR);
    if (waited < 0 || clock_gettime(CLOCK_MONOTONIC, &stop) != 0) return 125;
    int code = WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
    double wall = (stop.tv_sec - start.tv_sec) + (stop.tv_nsec - start.tv_nsec) / 1e9;
    printf("{\"exit\":%d,\"wall_s\":%.6f,\"rss_kib\":%ld}\n", code, wall, usage.ru_maxrss);
    return code;
}
