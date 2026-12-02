#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <d3dcompiler.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef HRESULT(WINAPI *PFN_D3DCompileFromFile)(
    LPCWSTR pFileName,
    const D3D_SHADER_MACRO *pDefines,
    ID3DInclude *pInclude,
    LPCSTR pEntrypoint,
    LPCSTR pTarget,
    UINT Flags1,
    UINT Flags2,
    ID3DBlob **ppCode,
    ID3DBlob **ppErrorMsgs
);

static wchar_t *utf8_to_wide(const char *s) {
    int len = MultiByteToWideChar(CP_UTF8, 0, s, -1, NULL, 0);
    if (len <= 0) return NULL;
    wchar_t *w = (wchar_t *)malloc((size_t)len * sizeof(wchar_t));
    if (!w) return NULL;
    MultiByteToWideChar(CP_UTF8, 0, s, -1, w, len);
    return w;
}

int main(int argc, char **argv) {
    const char *target = NULL;
    const char *entry = NULL;
    const char *header_out = NULL;
    const char *var_name = "g_main";
    const char *input_file = NULL;
    UINT flags = D3DCOMPILE_ENABLE_STRICTNESS;

    for (int i = 1; i < argc; i++) {
        if ((strcmp(argv[i], "/T") == 0 || strcmp(argv[i], "-T") == 0) && i + 1 < argc) {
            target = argv[++i];
        } else if ((strcmp(argv[i], "/E") == 0 || strcmp(argv[i], "-E") == 0) && i + 1 < argc) {
            entry = argv[++i];
        } else if ((strcmp(argv[i], "/Fh") == 0 || strcmp(argv[i], "-Fh") == 0) && i + 1 < argc) {
            header_out = argv[++i];
        } else if ((strcmp(argv[i], "/Vn") == 0 || strcmp(argv[i], "-Vn") == 0) && i + 1 < argc) {
            var_name = argv[++i];
        } else if (strcmp(argv[i], "/O3") == 0 || strcmp(argv[i], "-O3") == 0) {
            flags |= D3DCOMPILE_OPTIMIZATION_LEVEL3;
        } else if (strcmp(argv[i], "/O2") == 0 || strcmp(argv[i], "-O2") == 0) {
            flags |= D3DCOMPILE_OPTIMIZATION_LEVEL2;
        } else if (strcmp(argv[i], "/O1") == 0 || strcmp(argv[i], "-O1") == 0) {
            flags |= D3DCOMPILE_OPTIMIZATION_LEVEL1;
        } else if (strcmp(argv[i], "/Od") == 0 || strcmp(argv[i], "-Od") == 0) {
            flags |= D3DCOMPILE_SKIP_OPTIMIZATION;
        } else if (strcmp(argv[i], "/Zi") == 0 || strcmp(argv[i], "-Zi") == 0) {
            flags |= D3DCOMPILE_DEBUG;
        } else if (argv[i][0] != '/' && argv[i][0] != '-') {
            input_file = argv[i];
        }
    }

    if (!target || !entry || !header_out || !input_file) {
        fprintf(stderr, "fxc_shim: missing required args (/T /E /Fh <file>)\n");
        return 1;
    }

    HMODULE dll = LoadLibraryA("d3dcompiler_47.dll");
    if (!dll) {
        fprintf(stderr, "fxc_shim: failed to load d3dcompiler_47.dll\n");
        return 1;
    }

    PFN_D3DCompileFromFile fn_compile =
        (PFN_D3DCompileFromFile)(void *)GetProcAddress(dll, "D3DCompileFromFile");
    if (!fn_compile) {
        fprintf(stderr, "fxc_shim: D3DCompileFromFile not found in d3dcompiler_47.dll\n");
        FreeLibrary(dll);
        return 1;
    }

    wchar_t *wpath = utf8_to_wide(input_file);
    if (!wpath) {
        fprintf(stderr, "fxc_shim: invalid input file path\n");
        FreeLibrary(dll);
        return 1;
    }

    ID3DBlob *code = NULL;
    ID3DBlob *errors = NULL;
    HRESULT hr = fn_compile(
        wpath,
        NULL,
        D3D_COMPILE_STANDARD_FILE_INCLUDE,
        entry,
        target,
        flags,
        0,
        &code,
        &errors
    );
    free(wpath);

    if (FAILED(hr) || !code) {
        if (errors) {
            const char *msg = (const char *)errors->lpVtbl->GetBufferPointer(errors);
            fprintf(stderr, "%s\n", msg ? msg : "shader compilation failed");
            errors->lpVtbl->Release(errors);
        } else {
            fprintf(stderr, "fxc_shim: D3DCompileFromFile failed (HRESULT=0x%08lX)\n", (unsigned long)hr);
        }
        if (code) code->lpVtbl->Release(code);
        FreeLibrary(dll);
        return 1;
    }
    if (errors) errors->lpVtbl->Release(errors);

    const unsigned char *bytes = (const unsigned char *)code->lpVtbl->GetBufferPointer(code);
    SIZE_T size = code->lpVtbl->GetBufferSize(code);

    FILE *fp = fopen(header_out, "wb");
    if (!fp) {
        fprintf(stderr, "fxc_shim: failed to open output %s\n", header_out);
        code->lpVtbl->Release(code);
        FreeLibrary(dll);
        return 1;
    }

    fprintf(fp, "const BYTE %s[] =\n{\n", var_name);
    for (SIZE_T i = 0; i < size; i++) {
        if (i % 12 == 0) fprintf(fp, "    ");
        fprintf(fp, "0x%02x%s", bytes[i], (i + 1 < size) ? ", " : "");
        if (i % 12 == 11 || i + 1 == size) fprintf(fp, "\n");
    }
    fprintf(fp, "};\n");
    fclose(fp);

    code->lpVtbl->Release(code);
    FreeLibrary(dll);
    return 0;
}
