#include "my_application.h"

#include <dlfcn.h>
#include <cstdio>
#include <cstring>

int main(int argc, char** argv) {
  // OpenSSH may have no display. Do not initialize GTK or a Flutter engine.
  if (argc > 1 && std::strcmp(argv[1], "ssh-proxy") == 0) {
    using Entry = int (*)(int, const char* const*);
    void* library = dlopen("libpb_mapper_ffi.so", RTLD_NOW | RTLD_LOCAL);
    auto entry = library ? reinterpret_cast<Entry>(dlsym(library, "pb_mapper_cli_main")) : nullptr;
    if (!entry) {
      std::fputs("Cannot load the pb-mapper SSH proxy.\n", stderr);
      return 1;
    }
    return entry(argc - 1, argv + 1);
  }
  g_autoptr(MyApplication) app = my_application_new();
  return g_application_run(G_APPLICATION(app), argc, argv);
}
