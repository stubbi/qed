/* Replays the file lookups of one Lean import without mapping anything (ADR 0027, ADR 0029).
 *
 * Each line of OPS is "S <path>" or "O <path>". "S" is a stat, as Lean's `pathExists` and
 * `isDir` do. "O" is open, fstat, a 64-byte read of the header and close, as
 * lean_compacted_region_read does before it maps the file. In a path, "$E" is replaced with the
 * environment root, "$T" with the toolchain directory and "$W" with the work directory, from the
 * arguments. Prints the counts and the wall time of the loop. */
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

static void expand(const char *in, char *out, size_t cap, const char *env, const char *tc,
                   const char *work) {
  size_t n = 0;
  for (; *in && n + 1 < cap; in++) {
    const char *with = NULL;
    if (in[0] == '$' && in[1] == 'E') with = env;
    if (in[0] == '$' && in[1] == 'T') with = tc;
    if (in[0] == '$' && in[1] == 'W') with = work;
    if (with) {
      size_t len = strlen(with);
      if (n + len + 1 >= cap) break;
      memcpy(out + n, with, len);
      n += len;
      in++;
    } else {
      out[n++] = *in;
    }
  }
  out[n] = 0;
}

int main(int argc, char **argv) {
  if (argc != 5) {
    fprintf(stderr, "usage: replay OPS ENV_ROOT TOOLCHAIN_DIR WORK_DIR\n");
    return 2;
  }
  FILE *f = fopen(argv[1], "r");
  if (!f) {
    perror("ops");
    return 2;
  }
  static char line[8192], path[8192];
  long stats = 0, opens = 0, missing = 0;
  struct timespec a, b;
  clock_gettime(CLOCK_MONOTONIC, &a);
  while (fgets(line, sizeof line, f)) {
    line[strcspn(line, "\n")] = 0;
    if (strlen(line) < 3) continue;
    expand(line + 2, path, sizeof path, argv[2], argv[3], argv[4]);
    struct stat st;
    if (line[0] == 'S') {
      if (stat(path, &st) != 0) missing++;
      stats++;
    } else if (line[0] == 'O') {
      int fd = open(path, O_RDONLY);
      if (fd < 0) {
        missing++;
        continue;
      }
      char hdr[64];
      fstat(fd, &st);
      if (read(fd, hdr, sizeof hdr) < 0) perror("read");
      close(fd);
      opens++;
    }
  }
  clock_gettime(CLOCK_MONOTONIC, &b);
  printf("stats %ld opens %ld missing %ld wall_s %.3f\n", stats, opens, missing,
         (b.tv_sec - a.tv_sec) + (b.tv_nsec - a.tv_nsec) / 1e9);
  return 0;
}
