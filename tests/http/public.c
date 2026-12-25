// Loaded before a test's program: 93.184.215.14, a public address, is
// reached on this machine, so that no network is needed.
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <dlfcn.h>
#include <netinet/in.h>
#include <string.h>
#include <sys/socket.h>

int connect(int fd, const struct sockaddr *address, socklen_t length) {
    int (*next)(int, const struct sockaddr *, socklen_t) = dlsym(RTLD_NEXT, "connect");
    struct sockaddr_in place;
    if (address->sa_family == AF_INET && length >= sizeof place) {
        memcpy(&place, address, sizeof place);
        if (place.sin_addr.s_addr == inet_addr("93.184.215.14")) {
            place.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
            return next(fd, (const struct sockaddr *)&place, sizeof place);
        }
    }
    return next(fd, address, length);
}
