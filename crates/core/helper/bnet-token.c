/* Writes a Battle.net launch token into the Wine registry the way the official client does. */
#include <windows.h>
#include <wincrypt.h>
#include <stdio.h>
#include <string.h>

static const BYTE ENTROPY[16] = {0xc8, 0x76, 0xf4, 0xae, 0x4c, 0x95, 0x2e, 0xfe,
                                 0xf2, 0xfa, 0x0f, 0x54, 0x19, 0xc0, 0x9c, 0x43};

static void key_path(char *out, size_t n, const char *code) {
    snprintf(out, n, "Software\\Blizzard Entertainment\\Battle.net\\Launch Options\\%s", code);
}

/* The token arrives in BNET_CLIENT_TOKEN: Proton does not forward stdin, and argv would show up in ps. */
static int read_token(char *buf, size_t n) {
    DWORD len = GetEnvironmentVariableA("BNET_CLIENT_TOKEN", buf, (DWORD)n);
    return (len == 0 || len >= n) ? 0 : (int)len;
}

static int set_str(HKEY k, const char *name, const char *val) {
    return RegSetValueExA(k, name, 0, REG_SZ, (const BYTE *)val, (DWORD)strlen(val) + 1) == ERROR_SUCCESS;
}

/* Sets a language, unless the one there may stay: `keep` lists it, or is "any". */
static int set_locale(HKEY k, const char *name, const char *val, const char *keep) {
    char cur[64];
    DWORD n = sizeof cur;
    if (RegGetValueA(k, NULL, name, RRF_RT_REG_SZ, NULL, cur, &n) == ERROR_SUCCESS && n > 1 && (!strcmp(keep, "any") || strstr(keep, cur))) return 1;
    return set_str(k, name, val);
}

/* write <code> <REGION> <text locale> <speech locale> <text to keep> <speech to keep>; token in BNET_CLIENT_TOKEN. */
static int cmd_write(const char *code, const char *region, char **locales) {
    char token[512], path[256];
    if (read_token(token, sizeof token) < 8) { fputs("BNET_CLIENT_TOKEN not set\n", stderr); return 2; }
    DATA_BLOB in = {(DWORD)strlen(token), (BYTE *)token}, ent = {sizeof ENTROPY, (BYTE *)ENTROPY}, out;
    if (!CryptProtectData(&in, NULL, &ent, NULL, NULL, 0, &out)) { fputs("CryptProtectData failed\n", stderr); return 3; }
    key_path(path, sizeof path, code);
    HKEY k;
    if (RegCreateKeyExA(HKEY_CURRENT_USER, path, 0, NULL, 0, KEY_ALL_ACCESS, NULL, &k, NULL) != ERROR_SUCCESS) { fputs("registry open failed\n", stderr); return 4; }
    int ok = RegSetValueExA(k, "WEB_TOKEN", 0, REG_BINARY, out.pbData, out.cbData) == ERROR_SUCCESS;
    ok = ok && set_str(k, "REGION", region);
    ok = ok && set_locale(k, "LOCALE", locales[0], locales[2]);
    ok = ok && set_locale(k, "LOCALE_AUDIO", locales[1], locales[3]);
    RegCloseKey(k);
    LocalFree(out.pbData);
    puts(ok ? "ok" : "failed");
    return ok ? 0 : 5;
}

static int cmd_clear(const char *code) {
    char path[256];
    key_path(path, sizeof path, code);
    HKEY k;
    if (RegOpenKeyExA(HKEY_CURRENT_USER, path, 0, KEY_ALL_ACCESS, &k) != ERROR_SUCCESS) { puts("ok"); return 0; }
    RegDeleteValueA(k, "WEB_TOKEN");
    RegCloseKey(k);
    puts("ok");
    return 0;
}

/* export <code>: decrypts the stored token and writes it to stdout (redirected to BNET_CLIENT_OUT by the caller). */
static int cmd_export(const char *code) {
    char path[256];
    key_path(path, sizeof path, code);
    HKEY k;
    if (RegOpenKeyExA(HKEY_CURRENT_USER, path, 0, KEY_READ, &k) != ERROR_SUCCESS) { puts("none"); return 0; }
    BYTE buf[2048]; DWORD n = sizeof buf, type = 0;
    LONG r = RegQueryValueExA(k, "WEB_TOKEN", NULL, &type, buf, &n);
    RegCloseKey(k);
    if (r != ERROR_SUCCESS) { puts("none"); return 0; }
    DATA_BLOB in = {n, buf}, ent = {sizeof ENTROPY, (BYTE *)ENTROPY}, out;
    if (!CryptUnprotectData(&in, NULL, &ent, NULL, NULL, 0, &out)) { puts("undecryptable"); return 0; }
    printf("%.*s\n", (int)out.cbData, (const char *)out.pbData);
    SecureZeroMemory(out.pbData, out.cbData);
    LocalFree(out.pbData);
    return 0;
}

/* set <code> <name> <value>: plain string value, e.g. GAME_ACCOUNT=WoW2. */
static int cmd_set(const char *code, const char *name, const char *value) {
    char path[256];
    key_path(path, sizeof path, code);
    HKEY k;
    if (RegCreateKeyExA(HKEY_CURRENT_USER, path, 0, NULL, 0, KEY_ALL_ACCESS, NULL, &k, NULL) != ERROR_SUCCESS) { puts("failed"); return 4; }
    int ok = set_str(k, name, value);
    RegCloseKey(k);
    puts(ok ? "ok" : "failed");
    return ok ? 0 : 5;
}

/* get <code> <name>: prints a plain string value or "none". */
static int cmd_get(const char *code, const char *name) {
    char path[256], buf[256];
    key_path(path, sizeof path, code);
    HKEY k;
    DWORD n = sizeof buf - 1, type = 0;
    if (RegOpenKeyExA(HKEY_CURRENT_USER, path, 0, KEY_READ, &k) != ERROR_SUCCESS) { puts("none"); return 0; }
    LONG r = RegQueryValueExA(k, name, NULL, &type, (BYTE *)buf, &n);
    RegCloseKey(k);
    if (r != ERROR_SUCCESS || type != REG_SZ) { puts("none"); return 0; }
    buf[n] = 0;
    puts(buf);
    return 0;
}

/* check <code>: decrypts the stored token and prints only its shape. */
static int cmd_check(const char *code) {
    char path[256];
    key_path(path, sizeof path, code);
    HKEY k;
    if (RegOpenKeyExA(HKEY_CURRENT_USER, path, 0, KEY_READ, &k) != ERROR_SUCCESS) { puts("none"); return 0; }
    BYTE buf[2048]; DWORD n = sizeof buf, type = 0;
    LONG r = RegQueryValueExA(k, "WEB_TOKEN", NULL, &type, buf, &n);
    RegCloseKey(k);
    if (r != ERROR_SUCCESS) { puts("none"); return 0; }
    DATA_BLOB in = {n, buf}, ent = {sizeof ENTROPY, (BYTE *)ENTROPY}, out;
    if (!CryptUnprotectData(&in, NULL, &ent, NULL, NULL, 0, &out)) { puts("undecryptable"); return 0; }
    printf("ok len=%lu prefix=%.3s\n", (unsigned long)out.cbData, (const char *)out.pbData);
    SecureZeroMemory(out.pbData, out.cbData);
    LocalFree(out.pbData);
    return 0;
}

int main(int argc, char **argv) {
    /* Proton drops the console, so results can also go to the file named by BNET_CLIENT_OUT. */
    char outp[512];
    if (GetEnvironmentVariableA("BNET_CLIENT_OUT", outp, sizeof outp) > 0) freopen(outp, "w", stdout);
    if (argc == 8 && !strcmp(argv[1], "write")) return cmd_write(argv[2], argv[3], argv + 4);
    if (argc == 3 && !strcmp(argv[1], "clear")) return cmd_clear(argv[2]);
    if (argc == 3 && !strcmp(argv[1], "check")) return cmd_check(argv[2]);
    if (argc == 3 && !strcmp(argv[1], "export")) return cmd_export(argv[2]);
    if (argc == 5 && !strcmp(argv[1], "set")) return cmd_set(argv[2], argv[3], argv[4]);
    if (argc == 4 && !strcmp(argv[1], "get")) return cmd_get(argv[2], argv[3]);
    fputs("usage: bnet-token write <code> <REGION> <TEXT> <SPEECH> <KEEP_TEXT> <KEEP_SPEECH> | clear <code> | check <code> | set <code> <name> <value> | get <code> <name>\n", stderr);
    return 1;
}
