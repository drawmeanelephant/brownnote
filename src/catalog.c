#include "catalog.h"
#include <fcntl.h>
#include <stdbool.h>
#include <sys/stat.h>
#include <unistd.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

struct catalog_metadata {
	const char *effect, *pot;
	int max, def;
	const char *json;
};
#include "catalog_metadata.h"

/* A different bench may assign different meanings to identical raw pots. */
static bool matches_build(const char *path)
{
	if (!catalog_bench_hash)
		return false;
	/* A replacement between discovery and open must not block on a FIFO. */
	int fd = open(path, O_RDONLY | O_NONBLOCK | O_NOFOLLOW | O_CLOEXEC);
	if (fd < 0)
		return false;
	struct stat st;
	if (fstat(fd, &st) || !S_ISREG(st.st_mode)) {
		close(fd);
		return false;
	}
	FILE *file = fdopen(fd, "rb");
	if (!file) {
		close(fd);
		return false;
	}
	uint64_t hash = UINT64_C(14695981039346656037);
	int ch;
	while ((ch = fgetc(file)) != EOF) {
		hash ^= (unsigned char)ch;
		hash *= UINT64_C(1099511628211);
	}
	bool match = !ferror(file) && hash == catalog_bench_hash;
	fclose(file);
	return match;
}

static void quoted(FILE *out, const char *value)
{
	fputc('"', out);
	for (; *value; value++) {
		unsigned char ch = *value;
		if (ch < 32)
			fprintf(out, "\\u%04x", ch);
		else {
			if (ch == '"' || ch == '\\')
				fputc('\\', out);
			fputc(ch, out);
		}
	}
	fputc('"', out);
}

static char *trim(char *s)
{
	s += strspn(s, " \t");
	size_t n = strlen(s);
	while (n && strchr(" \t\r\n", s[n - 1]))
		s[--n] = 0;
	return s;
}

static bool heading(FILE *out, char *line, char *effect, size_t capacity)
{
	char *mix = strstr(line, " [mix: ");
	if (!mix || line[strlen(line) - 1] != ']')
		return false;
	line[strlen(line) - 1] = 0;
	*mix = 0;
	mix += strlen(" [mix: ");
	if (strcmp(mix, "none") && strcmp(mix, "linear") &&
	    strcmp(mix, "equal power"))
		return false;
	char *always = strstr(line, " (always runs)");
	if (always && !always[strlen(" (always runs)")])
		*always = 0;
	else
		always = NULL;
	int length = snprintf(effect, capacity, "%s", trim(line));
	if (length <= 0 || (size_t)length >= capacity)
		return false;
	fputs("{\"name\":", out);
	quoted(out, effect);
	fprintf(out, ",\"always_runs\":%s,\"mix\":\"%s\",\"pots\":[",
		always ? "true" : "false", mix);
	return true;
}

static bool control(FILE *out, char *line, const char *effect, bool enrich)
{
	char *range = strstr(line, " 0..");
	int max, def, used = 0;
	if (!range ||
	    sscanf(range, " 0..%9d default %9d%n", &max, &def, &used) != 2 ||
	    def < 0 || def > max || (range[used] && range[used] != ' '))
		return false;
	*range = 0;
	char *name = trim(line);
	if (!*name)
		return false;
	fputs("{\"name\":", out);
	quoted(out, name);
	fprintf(out, ",\"max\":%d,\"default\":%d,\"unit\":", max, def);
	quoted(out, trim(range + used));
	if (enrich) {
		for (const struct catalog_metadata *m = catalog_metadata;
		     m->effect; m++) {
			if (m->max == max && m->def == def &&
			    !strcmp(m->effect, effect) &&
			    !strcmp(m->pot, name)) {
				fprintf(out, ",\"metadata\":%s", m->json);
				break;
			}
		}
	}
	fputc('}', out);
	return true;
}

static bool parse_listing(FILE *in, FILE *out, bool enrich)
{
	char line[4096], effect[sizeof(line)] = "";
	bool have_pot = false;
	size_t lines = 0;
	fputs("{\"schema_version\":1,\"effects\":[", out);
	while (fgets(line, sizeof(line), in)) {
		if (++lines > 4096 || !strchr(line, '\n'))
			return false;
		bool pot = line[0] == ' ' || line[0] == '\t';
		char *text = trim(line);
		if (!*text)
			continue;
		if (!pot) {
			if (*effect)
				fputs("]},", out);
			if (!heading(out, text, effect, sizeof(effect)))
				return false;
			have_pot = false;
		} else {
			if (have_pot)
				fputc(',', out);
			if (!*effect || !control(out, text, effect, enrich))
				return false;
			have_pot = true;
		}
	}
	fputs("]}]}\n", out);
	return *effect && !ferror(in) && !ferror(out);
}

char *catalog_json(FILE *listing, const char *bench)
{
	char *json = NULL;
	size_t len;
	FILE *out = open_memstream(&json, &len);
	if (!out)
		return NULL;
	bool ok = parse_listing(listing, out, matches_build(bench));
	if (fclose(out) || !ok) {
		free(json);
		return NULL;
	}
	return json;
}
