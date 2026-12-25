typedef struct VanaSession VanaSession;
VanaSession *vana_open(const char *secrets);
const char *vana_step(VanaSession *session, const char *input);
void vana_close(VanaSession *session);
