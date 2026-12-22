#ifndef BROWNNOTE_CATALOG_H
#define BROWNNOTE_CATALOG_H

#include <stdio.h>

/* Caller owns the returned JSON. NULL indicates an invalid listing. */
char *catalog_json(FILE *listing, const char *bench);

#endif
