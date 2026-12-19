/* One kernel slot for the export-input bench (bench/kernel-export-input only, not for main).
 *
 *   slot [--hold GOFILE] INPUT -- KERNEL ARGS...
 *
 * Starts KERNEL with pipes on its standard input and output, waits for its "ready" line, and
 * prints one JSON line with the time to ready, the CPU time used so far and the PSS and RSS of the
 * process (/proc/PID/smaps_rollup). With --hold it then waits until GOFILE exists. It writes INPUT
 * to the kernel's standard input, closes it, reads the kernel's output to the end, waits for it and
 * prints a second JSON line: exit status, CPU time in all and after ready, peak RSS, the wall time
 * of the check and the kernel's last output line. This is what `PreparedKernel::check` measures
 * in crates/qed-verify/src/kernel_export.rs, without the CPU limit. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static double now_ms(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec * 1e3 + t.tv_nsec / 1e6;
}

static long cpu_ms(pid_t pid) {
  char path[64], buf[4096];
  snprintf(path, sizeof path, "/proc/%d/stat", pid);
  FILE *f = fopen(path, "r");
  if (!f) return -1;
  size_t n = fread(buf, 1, sizeof buf - 1, f);
  fclose(f);
  buf[n] = 0;
  char *p = strrchr(buf, ')');
  if (!p) return -1;
  unsigned long ut = 0, st = 0;
  /* Fields after the command: state is 3, utime 14, stime 15. */
  if (sscanf(p + 2, "%*c %*d %*d %*d %*d %*d %*u %*u %*u %*u %*u %lu %lu", &ut, &st) != 2) return -1;
  return (long)((ut + st) * 1000 / sysconf(_SC_CLK_TCK));
}

static long rollup_kb(pid_t pid, const char *key) {
  char path[64], line[256];
  snprintf(path, sizeof path, "/proc/%d/smaps_rollup", pid);
  FILE *f = fopen(path, "r");
  if (!f) return -1;
  long v = -1;
  size_t k = strlen(key);
  while (fgets(line, sizeof line, f))
    if (strncmp(line, key, k) == 0 && line[k] == ':') { v = atol(line + k + 1); break; }
  fclose(f);
  return v;
}

static void json_str(const char *s) {
  putchar('"');
  for (; *s; s++) {
    unsigned char c = (unsigned char)*s;
    if (c == '"' || c == '\\') printf("\\%c", c);
    else if (c < 0x20) printf("\\u%04x", c);
    else putchar(c);
  }
  putchar('"');
}

int main(int argc, char **argv) {
  const char *hold = NULL;
  int i = 1;
  if (i + 1 < argc && strcmp(argv[i], "--hold") == 0) { hold = argv[i + 1]; i += 2; }
  if (i + 2 >= argc || strcmp(argv[i + 1], "--") != 0) {
    fprintf(stderr, "usage: slot [--hold GOFILE] INPUT -- KERNEL ARGS...\n");
    return 2;
  }
  const char *input = argv[i];
  char **kargv = argv + i + 2;
  int in[2], out[2];
  if (pipe(in) || pipe(out)) { perror("pipe"); return 2; }
  signal(SIGPIPE, SIG_IGN);
  double t0 = now_ms();
  pid_t pid = fork();
  if (pid == 0) {
    dup2(in[0], 0);
    dup2(out[1], 1);
    close(in[0]); close(in[1]); close(out[0]); close(out[1]);
    execvp(kargv[0], kargv);
    perror("exec");
    _exit(127);
  }
  close(in[0]);
  close(out[1]);
  FILE *ko = fdopen(out[0], "r");
  char line[65536], last[65536] = "";
  int ready = 0;
  while (fgets(line, sizeof line, ko)) {
    if (strcmp(line, "ready\n") == 0) { ready = 1; break; }
    snprintf(last, sizeof last, "%s", line);
  }
  double t_ready = now_ms();
  long cpu_ready = ready ? cpu_ms(pid) : -1;
  long pss = ready ? rollup_kb(pid, "Pss") : -1;
  long rss = ready ? rollup_kb(pid, "Rss") : -1;
  printf("{\"ready\":%s,\"pid\":%d,\"ready_ms\":%.0f,\"cpu_ready_ms\":%ld,\"pss_ready_kb\":%ld,\"rss_ready_kb\":%ld}\n",
         ready ? "true" : "false", pid, t_ready - t0, cpu_ready, pss, rss);
  fflush(stdout);
  if (ready && hold) {
    struct stat st;
    while (stat(hold, &st) != 0) usleep(20000);
  }
  double t1 = now_ms();
  if (ready) {
    int fd = open(input, O_RDONLY);
    if (fd < 0) { perror(input); kill(pid, SIGKILL); }
    else {
      char buf[65536];
      ssize_t n;
      while ((n = read(fd, buf, sizeof buf)) > 0) {
        ssize_t off = 0;
        while (off < n) {
          ssize_t w = write(in[1], buf + off, n - off);
          if (w < 0) { if (errno == EINTR) continue; off = n; n = 0; break; }
          off += w;
        }
        if (n == 0) break;
      }
      close(fd);
    }
  }
  close(in[1]);
  while (fgets(line, sizeof line, ko)) snprintf(last, sizeof last, "%s", line);
  size_t L = strlen(last);
  if (L && last[L - 1] == '\n') last[L - 1] = 0;
  int status = 0;
  struct rusage ru;
  wait4(pid, &status, 0, &ru);
  double t2 = now_ms();
  long total = ru.ru_utime.tv_sec * 1000 + ru.ru_utime.tv_usec / 1000 + ru.ru_stime.tv_sec * 1000 +
               ru.ru_stime.tv_usec / 1000;
  printf("{\"exit\":%d,\"signal\":%d,\"cpu_total_ms\":%ld,\"cpu_check_ms\":%ld,\"maxrss_kb\":%ld,\"check_wall_ms\":%.0f,\"last\":",
         WIFEXITED(status) ? WEXITSTATUS(status) : -1, WIFSIGNALED(status) ? WTERMSIG(status) : 0, total,
         cpu_ready >= 0 ? total - cpu_ready : -1, ru.ru_maxrss, t2 - t1);
  json_str(last);
  printf("}\n");
  return 0;
}
