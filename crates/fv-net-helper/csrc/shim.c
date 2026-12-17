// Petit shim C pour vmnet.framework : l'API utilise des blocs Objective-C (callbacks), que Rust ne
// sait pas écrire. Le shim n'expose que des fonctions C simples ; toute la logique (politique,
// protocole, relais) reste en Rust. Aucun programme externe n'est lancé, aucun fichier écrit.
#include <arpa/inet.h>
#include <dispatch/dispatch.h>
#include <errno.h>
#include <fcntl.h>
#include <ifaddrs.h>
#include <net/if.h>
#include <net/if_dl.h>
#include <net/if_media.h>
#include <net/if_types.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/sockio.h>
#include <unistd.h>
#include <vmnet/vmnet.h>
#include <xpc/xpc.h>

typedef struct fvv {
    interface_ref ifc;
    dispatch_queue_t q;
    int wake_r, wake_w;
} fvv_t;

#define FVV_STR 64

struct startres {
    vmnet_return_t status;
    dispatch_semaphore_t sem;
    char mac[FVV_STR], start[FVV_STR], end[FVV_STR], mask[FVV_STR];
    uint64_t mtu, max;
};

static void copy_str(xpc_object_t params, const char *key, char *out) {
    out[0] = 0;
    const char *s = params ? xpc_dictionary_get_string(params, key) : NULL;
    if (s) {
        strncpy(out, s, FVV_STR - 1);
        out[FVV_STR - 1] = 0;
    }
}

// mode : 0 = pont (bridged), 1 = hôte seul. Renvoie le code vmnet_return_t (1000 = succès) ou
// -1 (ressources), -2 (délai dépassé), -3 (démarrage refusé immédiatement).
int fvv_open(int mode, const char *iface, const char *start, const char *end, const char *mask,
             int timeout_s, fvv_t **out, char *mac, uint32_t *mtu, uint32_t *max_pkt,
             char *start_out, char *end_out, char *mask_out) {
    *out = NULL;
    fvv_t *v = calloc(1, sizeof(*v));
    if (!v) return -1;
    int p[2];
    if (pipe(p) != 0) { free(v); return -1; }
    fcntl(p[0], F_SETFL, O_NONBLOCK);
    fcntl(p[1], F_SETFL, O_NONBLOCK);
    fcntl(p[0], F_SETFD, FD_CLOEXEC);
    fcntl(p[1], F_SETFD, FD_CLOEXEC);
    v->wake_r = p[0];
    v->wake_w = p[1];
    v->q = dispatch_queue_create("io.github.ferrovisor.net-helper.vmnet", DISPATCH_QUEUE_SERIAL);

    xpc_object_t desc = xpc_dictionary_create(NULL, NULL, 0);
    xpc_dictionary_set_uint64(desc, vmnet_operation_mode_key,
                              mode == 0 ? VMNET_BRIDGED_MODE : VMNET_HOST_MODE);
    if (mode == 0 && iface) xpc_dictionary_set_string(desc, vmnet_shared_interface_name_key, iface);
    if (mode == 1 && start && end && mask) {
        xpc_dictionary_set_string(desc, vmnet_start_address_key, start);
        xpc_dictionary_set_string(desc, vmnet_end_address_key, end);
        xpc_dictionary_set_string(desc, vmnet_subnet_mask_key, mask);
    }

    // Résultat sur le tas : si vmnet répond après le délai, le callback n'écrit pas dans une pile morte.
    struct startres *res = calloc(1, sizeof(*res));
    if (!res) { close(p[0]); close(p[1]); free(v); return -1; }
    res->status = VMNET_FAILURE;
    res->sem = dispatch_semaphore_create(0);
    interface_ref ifc = vmnet_start_interface(desc, v->q, ^(vmnet_return_t st, xpc_object_t params) {
        res->status = st;
        if (st == VMNET_SUCCESS && params) {
            copy_str(params, vmnet_mac_address_key, res->mac);
            copy_str(params, vmnet_start_address_key, res->start);
            copy_str(params, vmnet_end_address_key, res->end);
            copy_str(params, vmnet_subnet_mask_key, res->mask);
            res->mtu = xpc_dictionary_get_uint64(params, vmnet_mtu_key);
            res->max = xpc_dictionary_get_uint64(params, vmnet_max_packet_size_key);
        }
        dispatch_semaphore_signal(res->sem);
    });
    if (!ifc) {
        close(p[0]); close(p[1]);
        free(v);
        free(res);
        return -3;
    }
    if (dispatch_semaphore_wait(res->sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)timeout_s * NSEC_PER_SEC)) != 0) {
        // Le démarrage n'a jamais répondu : on abandonne les objets (fuite bornée à un essai).
        return -2;
    }
    vmnet_return_t status = res->status;
    if (status != VMNET_SUCCESS) {
        close(p[0]); close(p[1]);
        free(v);
        free(res);
        return (int)status;
    }
    v->ifc = ifc;
    int wake_w = v->wake_w;
    vmnet_interface_set_event_callback(ifc, VMNET_INTERFACE_PACKETS_AVAILABLE, v->q,
        ^(interface_event_t ev, xpc_object_t info) {
            (void)ev; (void)info;
            char b = 1;
            (void)write(wake_w, &b, 1);
        });
    strncpy(mac, res->mac, FVV_STR - 1); mac[FVV_STR - 1] = 0;
    strncpy(start_out, res->start, FVV_STR - 1); start_out[FVV_STR - 1] = 0;
    strncpy(end_out, res->end, FVV_STR - 1); end_out[FVV_STR - 1] = 0;
    strncpy(mask_out, res->mask, FVV_STR - 1); mask_out[FVV_STR - 1] = 0;
    *mtu = (uint32_t)res->mtu;
    *max_pkt = (uint32_t)res->max;
    free(res);
    *out = v;
    return (int)VMNET_SUCCESS;
}

int fvv_wake_fd(fvv_t *v) { return v->wake_r; }

void fvv_drain(fvv_t *v) {
    char b[256];
    while (read(v->wake_r, b, sizeof b) > 0) {}
}

// 1 : une trame lue (longueur dans *len) ; 0 : rien à lire ; < 0 : -code vmnet.
int fvv_read(fvv_t *v, uint8_t *buf, size_t cap, size_t *len) {
    struct iovec iov = { buf, cap };
    struct vmpktdesc pd = { .vm_pkt_size = cap, .vm_pkt_iov = &iov, .vm_pkt_iovcnt = 1, .vm_flags = 0 };
    int cnt = 1;
    vmnet_return_t r = vmnet_read(v->ifc, &pd, &cnt);
    if (r != VMNET_SUCCESS) return -(int)r;
    if (cnt < 1) return 0;
    *len = pd.vm_pkt_size;
    return 1;
}

// 1 : trame écrite ; 0 : refusée ; < 0 : -code vmnet.
int fvv_write(fvv_t *v, const uint8_t *buf, size_t len) {
    struct iovec iov = { (void *)buf, len };
    struct vmpktdesc pd = { .vm_pkt_size = len, .vm_pkt_iov = &iov, .vm_pkt_iovcnt = 1, .vm_flags = 0 };
    int cnt = 1;
    vmnet_return_t r = vmnet_write(v->ifc, &pd, &cnt);
    if (r != VMNET_SUCCESS) return -(int)r;
    return cnt >= 1 ? 1 : 0;
}

void fvv_close(fvv_t *v) {
    if (!v) return;
    if (v->ifc) {
        dispatch_semaphore_t sem = dispatch_semaphore_create(0);
        vmnet_return_t r = vmnet_stop_interface(v->ifc, v->q, ^(vmnet_return_t st) {
            (void)st;
            dispatch_semaphore_signal(sem);
        });
        if (r == VMNET_SUCCESS)
            dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 5 * NSEC_PER_SEC));
    }
    close(v->wake_r);
    close(v->wake_w);
    free(v);
}

// Classe d'une interface : -1 absente, 0 pas Ethernet (boucle locale, tunnel, pont…), 1 Ethernet
// filaire, 2 Wi-Fi. Lecture seule (getifaddrs + SIOCGIFMEDIA), sans privilège.
int fvv_iface_class(const char *name) {
    struct ifaddrs *head = NULL;
    if (getifaddrs(&head) != 0) return -1;
    int found = 0, ether = 0;
    for (struct ifaddrs *a = head; a; a = a->ifa_next) {
        if (strcmp(a->ifa_name, name) != 0) continue;
        found = 1;
        if (a->ifa_addr && a->ifa_addr->sa_family == AF_LINK &&
            ((struct sockaddr_dl *)a->ifa_addr)->sdl_type == IFT_ETHER)
            ether = 1;
    }
    freeifaddrs(head);
    if (!found) return -1;
    if (!ether) return 0;
    int s = socket(AF_INET, SOCK_DGRAM, 0);
    if (s < 0) return 1;
    struct ifmediareq ifm;
    memset(&ifm, 0, sizeof ifm);
    strncpy(ifm.ifm_name, name, sizeof(ifm.ifm_name) - 1);
    int cls = 1;
    if (ioctl(s, SIOCGIFMEDIA, &ifm) == 0) {
        if (IFM_TYPE(ifm.ifm_current) == IFM_IEEE80211 || IFM_TYPE(ifm.ifm_active) == IFM_IEEE80211)
            cls = 2;
    }
    close(s);
    return cls;
}

// Adresse MAC (6 octets) de l'interface ; 0 si trouvée.
int fvv_iface_mac(const char *name, uint8_t *mac) {
    struct ifaddrs *head = NULL;
    if (getifaddrs(&head) != 0) return -1;
    int rc = -1;
    for (struct ifaddrs *a = head; a; a = a->ifa_next) {
        if (strcmp(a->ifa_name, name) != 0) continue;
        if (a->ifa_addr && a->ifa_addr->sa_family == AF_LINK) {
            struct sockaddr_dl *d = (struct sockaddr_dl *)a->ifa_addr;
            if (d->sdl_alen == 6) {
                memcpy(mac, LLADDR(d), 6);
                rc = 0;
            }
        }
    }
    freeifaddrs(head);
    return rc;
}
