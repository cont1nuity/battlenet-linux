/* Writes a Battle.net launch token into the Wine registry the way the official client does. */
#include <winsock2.h>
#include <windows.h>
#include <iphlpapi.h>
#include <wincrypt.h>
#include <cpuid.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

/* The random id of this installation. The official client and the games all read it from here. */
#define IDENTITY_KEY "Software\\Blizzard Entertainment\\Battle.net\\Identity"
#define IDENTITY_LEN 64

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

/* The sign-in server of each region, as the official client keeps them: a game looks up the one of its REGION here. */
static const char *const SERVERS[][2] = {
    {"CONNECTION_STRING_CN", "cn.actual.battlenet.com.cn"}, {"CONNECTION_STRING_CXX", "cn-ptr.actual.battle.net"},
    {"CONNECTION_STRING_EU", "eu.actual.battle.net"},       {"CONNECTION_STRING_KR", "kr.actual.battle.net"},
    {"CONNECTION_STRING_US", "us.actual.battle.net"},       {"CONNECTION_STRING_XX", "test.actual.battle.net"},
};

/* Adds those that are missing: without them a test server region (XX) has no server to sign in at. */
static int write_servers(void) {
    char path[256];
    key_path(path, sizeof path, "BNA");
    HKEY k;
    if (RegCreateKeyExA(HKEY_CURRENT_USER, path, 0, NULL, 0, KEY_ALL_ACCESS, NULL, &k, NULL) != ERROR_SUCCESS) return 0;
    int ok = 1;
    for (size_t i = 0; i < sizeof SERVERS / sizeof *SERVERS; i++) {
        DWORD n = 0;
        if (RegGetValueA(k, NULL, SERVERS[i][0], RRF_RT_REG_SZ, NULL, NULL, &n) != ERROR_SUCCESS || n <= 1) ok = ok && set_str(k, SERVERS[i][0], SERVERS[i][1]);
    }
    RegCloseKey(k);
    return ok;
}

/* Sets a language, unless the one there may stay: `keep` lists it, or is "any". */
static int set_locale(HKEY k, const char *name, const char *val, const char *keep) {
    char cur[64];
    DWORD n = sizeof cur;
    if (RegGetValueA(k, NULL, name, RRF_RT_REG_SZ, NULL, cur, &n) == ERROR_SUCCESS && n > 1 && (!strcmp(keep, "any") || strstr(keep, cur))) return 1;
    return set_str(k, name, val);
}

static int read_identity(BYTE *id) {
    DWORD n = IDENTITY_LEN;
    return RegGetValueA(HKEY_CURRENT_USER, IDENTITY_KEY, "Identity", RRF_RT_REG_BINARY, NULL, id, &n) == ERROR_SUCCESS && n == IDENTITY_LEN;
}

/* The id in BNET_CLIENT_IDENTITY, as hex. */
static int given_identity(BYTE *id) {
    char hex[IDENTITY_LEN * 2 + 1];
    if (GetEnvironmentVariableA("BNET_CLIENT_IDENTITY", hex, sizeof hex) != IDENTITY_LEN * 2) return 0;
    for (int i = 0; i < IDENTITY_LEN; i++) {
        unsigned b;
        if (sscanf(hex + i * 2, "%2x", &b) != 1) return 0;
        id[i] = (BYTE)b;
    }
    return 1;
}

/* The prefix's id. One without any gets the launcher's, so that all games of this PC share one, else a new one. */
static int ensure_identity(BYTE *id, int may_create) {
    if (read_identity(id)) return 1;
    if (!given_identity(id)) {
        HCRYPTPROV p;
        if (!may_create || !CryptAcquireContextA(&p, NULL, NULL, PROV_RSA_FULL, CRYPT_VERIFYCONTEXT | CRYPT_SILENT)) return 0;
        int made = CryptGenRandom(p, IDENTITY_LEN, id);
        CryptReleaseContext(p, 0);
        if (!made) return 0;
    }
    HKEY k;
    if (RegCreateKeyExA(HKEY_CURRENT_USER, IDENTITY_KEY, 0, NULL, 0, KEY_WRITE, NULL, &k, NULL) != ERROR_SUCCESS) return 0;
    int ok = RegSetValueExA(k, "Identity", 0, REG_BINARY, id, IDENTITY_LEN) == ERROR_SUCCESS;
    RegCloseKey(k);
    return ok;
}

/* FNV-1a */
static uint32_t hash(const void *data, size_t n) {
    const BYTE *p = data;
    uint32_t h = 0x811c9dc5;
    while (n--) h = (h ^ *p++) * 0x01000193;
    return h;
}

static uint32_t hash_num(const char *fmt, unsigned long long v) {
    char s[32];
    return hash(s, (size_t)snprintf(s, sizeof s, fmt, v));
}

static void cpu_hashes(uint32_t out[7]) {
    unsigned a = 0, b = 0, c = 0, d = 0;
    char vendor[13] = {0}, brand[49] = {0};
    __cpuid(0, a, b, c, d);
    memcpy(vendor, &b, 4); memcpy(vendor + 4, &d, 4); memcpy(vendor + 8, &c, 4);
    __cpuid(1, a, b, c, d);
    out[0] = hash_num("%llX", a);
    out[1] = hash_num("%llX", c);
    out[2] = hash_num("%llX", d);
    out[3] = out[4] = out[5] = hash(NULL, 0);
    unsigned top = __get_cpuid_max(0x80000000, NULL);
    if (top >= 0x80000001) {
        __cpuid(0x80000001, a, b, c, d);
        /* The bits that read differently in 32-bit and 64-bit programs. */
        int intel = !strcmp(vendor, "GenuineIntel");
        if (intel || !strcmp(vendor, "AuthenticAMD")) c &= ~1u;
        if (intel) d &= ~0x800u;
        out[3] = hash_num("%llX", c);
        out[4] = hash_num("%llX", d);
    }
    if (top >= 0x80000004) {
        unsigned r[12];
        for (unsigned i = 0; i < 3; i++) __cpuid(0x80000002 + i, r[i * 4], r[i * 4 + 1], r[i * 4 + 2], r[i * 4 + 3]);
        memcpy(brand, r, 48);
        out[5] = hash(brand, strlen(brand));
    }
    out[6] = hash(vendor, strlen(vendor));
}

static void adapter_hashes(uint32_t out[3]) {
    static IP_ADAPTER_INFO info[64];
    ULONG size = sizeof info;
    out[0] = out[1] = out[2] = hash(NULL, 0);
    if (GetAdaptersInfo(info, &size) != ERROR_SUCCESS) return;
    char mac[2 * MAX_ADAPTER_ADDRESS_LENGTH + 1] = {0};
    for (UINT i = 0; i < info->AddressLength && i < MAX_ADAPTER_ADDRESS_LENGTH; i++) snprintf(mac + i * 2, 3, "%.2X", info->Address[i]);
    out[0] = hash(info->AdapterName, strlen(info->AdapterName));
    out[1] = hash(info->Description, strlen(info->Description));
    out[2] = hash(mac, strlen(mac));
}

/* device: the id as hex, then the device description the official client sends with its login window. Only hashes
   leave this function. Names, order and formats are the official ones, spaces included. */
static int cmd_device(void) {
    static const char *const NAMES[23] = {"RGKY", "CPGE", "ULNG", "SLNG", "CNME", "UNME", "UTCO", "CARC", "CREV", "CLVL", "PMEM", "PSZE",
                                          "OVER", "CVRA", "CFTC", "CFTD", "CEFC", "CEFD", "CBRD", "CVEN", "ANME", "ADSC", "MAC"};
    BYTE id[IDENTITY_LEN];
    uint32_t v[23];
    if (!ensure_identity(id, 1)) { puts("failed"); return 6; }
    v[0] = hash(id, sizeof id);
    v[1] = hash_num("%04llX", GetACP());
    v[2] = hash_num("%04llX", GetUserDefaultLangID());
    v[3] = hash_num("%04llX", GetSystemDefaultLangID());

    /* As many bytes of the UTF-16 names as they have characters: that is how the official client does it. */
    WCHAR name[512];
    DWORD n = 512;
    v[4] = hash(name, GetComputerNameW(name, &n) ? n : 0);
    n = 512;
    v[5] = hash(name, GetUserNameW(name, &n) && n ? n - 1 : 0);

    char text[256];
    TIME_ZONE_INFORMATION tz = {0};
    GetTimeZoneInformation(&tz);
    v[6] = hash(text, (size_t)snprintf(text, sizeof text, "%ld", -tz.Bias));

    SYSTEM_INFO si;
    GetNativeSystemInfo(&si);
    v[7] = hash_num("%llu", si.wProcessorArchitecture);
    v[8] = hash_num("%llu", si.wProcessorRevision);
    v[9] = hash_num("%llu", si.wProcessorLevel);
    MEMORYSTATUSEX mem = {.dwLength = sizeof mem};
    GlobalMemoryStatusEx(&mem);
    v[10] = hash_num("%llu", mem.ullTotalPhys >> 20);
    v[11] = hash_num("%llu", mem.ullTotalPageFile >> 20);

    OSVERSIONINFOW os = {.dwOSVersionInfoSize = sizeof os};
    LONG(WINAPI *version)(OSVERSIONINFOW *) = (void *)GetProcAddress(GetModuleHandleW(L"ntdll.dll"), "RtlGetVersion");
    if (version) version(&os);
    v[12] = hash(text, (size_t)snprintf(text, sizeof text, "%lu.%lu.%lu.%lu %s", os.dwPlatformId, os.dwMajorVersion, os.dwMinorVersion, os.dwBuildNumber, (const char *)os.szCSDVersion));
    cpu_hashes(v + 13);
    adapter_hashes(v + 20);

    for (int i = 0; i < IDENTITY_LEN; i++) printf("%02x", id[i]);
    printf("\n{ ");
    for (int i = 0; i < 23; i++) printf("%s\"%s\" : %lu", i ? ", " : "", NAMES[i], (unsigned long)v[i]);
    puts(" }");
    return 0;
}

/* write <code> <REGION> <text locale> <speech locale> <text to keep> <speech to keep>; token in BNET_CLIENT_TOKEN. */
static int cmd_write(const char *code, const char *region, char **locales) {
    char token[512], path[256];
    BYTE id[IDENTITY_LEN];
    if (read_token(token, sizeof token) < 8) { fputs("BNET_CLIENT_TOKEN not set\n", stderr); return 2; }
    /* Before the game starts, which makes an id of its own when there is none. */
    ensure_identity(id, 0);
    DATA_BLOB in = {(DWORD)strlen(token), (BYTE *)token}, ent = {sizeof ENTROPY, (BYTE *)ENTROPY}, out;
    if (!CryptProtectData(&in, NULL, &ent, NULL, NULL, 0, &out)) { fputs("CryptProtectData failed\n", stderr); return 3; }
    key_path(path, sizeof path, code);
    HKEY k;
    if (RegCreateKeyExA(HKEY_CURRENT_USER, path, 0, NULL, 0, KEY_ALL_ACCESS, NULL, &k, NULL) != ERROR_SUCCESS) { fputs("registry open failed\n", stderr); return 4; }
    int ok = RegSetValueExA(k, "WEB_TOKEN", 0, REG_BINARY, out.pbData, out.cbData) == ERROR_SUCCESS;
    ok = ok && set_str(k, "REGION", region) && write_servers();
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

/* set <code> <name> <value> [<name> <value>...]: plain string values, e.g. REGION=XX GAME_ACCOUNT=WoW2. */
static int cmd_set(const char *code, int n, char **pairs) {
    char path[256];
    key_path(path, sizeof path, code);
    HKEY k;
    if (RegCreateKeyExA(HKEY_CURRENT_USER, path, 0, NULL, 0, KEY_ALL_ACCESS, NULL, &k, NULL) != ERROR_SUCCESS) { puts("failed"); return 4; }
    int ok = 1, region = 0;
    for (int i = 0; i + 1 < n; i += 2) {
        ok = ok && set_str(k, pairs[i], pairs[i + 1]);
        region |= !strcmp(pairs[i], "REGION");
    }
    RegCloseKey(k);
    if (region) ok = ok && write_servers();
    puts(ok ? "ok" : "failed");
    return ok ? 0 : 5;
}

/* ask <code> <REGION>: sets the region and takes the game account out, so that the game asks for one. Prints the one that
   was there, or "none". */
static int cmd_ask(const char *code, const char *region) {
    char path[256], account[64] = "none";
    DWORD n = sizeof account;
    key_path(path, sizeof path, code);
    HKEY k;
    if (RegCreateKeyExA(HKEY_CURRENT_USER, path, 0, NULL, 0, KEY_ALL_ACCESS, NULL, &k, NULL) != ERROR_SUCCESS) { puts("failed"); return 4; }
    if (RegGetValueA(k, NULL, "GAME_ACCOUNT", RRF_RT_REG_SZ, NULL, account, &n) != ERROR_SUCCESS || n <= 1) strcpy(account, "none");
    LONG gone = RegDeleteValueA(k, "GAME_ACCOUNT");
    int ok = (gone == ERROR_SUCCESS || gone == ERROR_FILE_NOT_FOUND) && set_str(k, "REGION", region) && write_servers();
    RegCloseKey(k);
    puts(ok ? account : "failed");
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
    if (argc >= 5 && argc % 2 == 1 && !strcmp(argv[1], "set")) return cmd_set(argv[2], argc - 3, argv + 3);
    if (argc == 4 && !strcmp(argv[1], "get")) return cmd_get(argv[2], argv[3]);
    if (argc == 4 && !strcmp(argv[1], "ask")) return cmd_ask(argv[2], argv[3]);
    if (argc == 2 && !strcmp(argv[1], "device")) return cmd_device();
    fputs("usage: bnet-token write <code> <REGION> <TEXT> <SPEECH> <KEEP_TEXT> <KEEP_SPEECH> | clear <code> | check <code> | set <code> <name> <value>... | get <code> <name> | ask <code> <REGION> | device\n", stderr);
    return 1;
}
