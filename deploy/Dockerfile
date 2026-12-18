FROM scratch
COPY --chmod=0555 blog-backend /blog-backend
COPY --chown=10001:10001 empty/ /data/
USER 10001:10001
ENV BLOG_BIND=0.0.0.0:4318 BLOG_DB=/data/blog.sqlite3 BLOG_MEDIA_BASE=/api/v1/media
EXPOSE 4318
ENTRYPOINT ["/blog-backend"]
