// One immutable BVH per model part. Each query owns its callbacks and object.
#include <btBulletCollisionCommon.h>
#include <memory>

static_assert(sizeof(btScalar) == sizeof(float), "Use single precision Bullet");
static btVector3 vec(const float *v) { return {v[0], v[1], v[2]}; }

struct Mesh {
    btTriangleMesh triangles;
    std::unique_ptr<btBvhTriangleMeshShape> shape;
};

extern "C" Mesh *dz_mesh_new(const float *vertices, size_t count) noexcept {
    try {
        std::unique_ptr<Mesh> mesh(new Mesh);
        for (size_t i = 0; i < count; ++i, vertices += 9)
            mesh->triangles.addTriangle(vec(vertices), vec(vertices+3), vec(vertices+6));
        mesh->shape.reset(new btBvhTriangleMeshShape(&mesh->triangles, true));
        mesh->shape->setMargin(0);
        return mesh.release();
    } catch (...) { return nullptr; }
}
extern "C" void dz_mesh_free(Mesh *mesh) noexcept { delete mesh; }

extern "C" float dz_mesh_cast(const Mesh *mesh, const float *a, const float *b,
                              const float *basis, const float *half) noexcept {
    try {
        const btTransform from(btQuaternion::getIdentity(), vec(a)), to(btQuaternion::getIdentity(), vec(b));
        btCollisionObject object;
        object.setCollisionShape(mesh->shape.get());
        const btMatrix3x3 rows(basis[0],basis[1],basis[2],basis[3],basis[4],basis[5],basis[6],basis[7],basis[8]);
        const btTransform placement(rows.transpose(), btVector3(0,0,0));
        object.setWorldTransform(placement);
        if (half[0] == 0) {
            btCollisionWorld::ClosestRayResultCallback hit(vec(a),vec(b));
            btCollisionWorld::rayTestSingle(from,to,&object,mesh->shape.get(),placement,hit);
            return hit.hasHit() ? hit.m_closestHitFraction : -1;
        }
        btBoxShape box(vec(half));
        box.setMargin(0);
        btCollisionWorld::ClosestConvexResultCallback hit(vec(a),vec(b));
        btCollisionWorld::objectQuerySingle(&box,from,to,&object,mesh->shape.get(),placement,hit,0);
        return hit.hasHit() ? hit.m_closestHitFraction : -1;
    } catch (...) { return -2; }
}
