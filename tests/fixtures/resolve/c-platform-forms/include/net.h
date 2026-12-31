#ifndef NET_H
#define NET_H
#   // a line without a directive
#define NET_API
#define FAR
NET_API void net_close(int id);
NET_API int net_open(const char *name, int flags);
NET_API int net_wait(int id);
NET_API int net_kept(int id);
#endif
