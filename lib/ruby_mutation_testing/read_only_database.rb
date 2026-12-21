# frozen_string_literal: true

module RubyMutationTesting
  # Extend only the verified named Rails configuration. Each new adapter has to
  # check its own physical session, including after a reset, reconnect or fork.
  module ReadOnlyDatabase
    def new_connection
      super.extend(Session)
    end

    # A read-only transaction default alone can be overridden by the client.
    # Check effective grants (including PUBLIC), ownership and role changes too.
    module Session
      CHECK = <<~SQL
        SELECT 1
        FROM pg_catalog.pg_roles r, pg_catalog.pg_database d
        WHERE r.rolname = current_user AND current_user = session_user AND session_user = $1
          AND d.datname = pg_catalog.current_database() AND d.datname = $2
          AND pg_catalog.current_setting('transaction_read_only') = 'on'
          AND NOT (r.rolsuper OR r.rolcreatedb OR r.rolcreaterole OR r.rolreplication OR r.rolbypassrls)
          AND NOT EXISTS (SELECT FROM pg_catalog.pg_auth_members WHERE member = r.oid)
          AND d.datdba <> r.oid AND NOT pg_catalog.has_database_privilege(d.oid, 'CREATE')
          AND NOT EXISTS (
            SELECT FROM pg_catalog.pg_shdepend
            WHERE dbid = d.oid AND refclassid = 'pg_catalog.pg_authid'::pg_catalog.regclass
              AND refobjid = r.oid AND deptype = 'o'
          )
          AND NOT EXISTS (SELECT FROM pg_catalog.pg_namespace WHERE pg_catalog.has_schema_privilege(oid, 'CREATE'))
          AND NOT EXISTS (
            SELECT FROM pg_catalog.pg_class
            -- PostgreSQL grants UPDATE on this session-only view to PUBLIC.
            WHERE oid <> 'pg_catalog.pg_settings'::pg_catalog.regclass
            AND CASE WHEN relkind = 'S' THEN pg_catalog.has_sequence_privilege(oid, 'USAGE, UPDATE')
              WHEN relkind IN ('r', 'p', 'v', 'm', 'f') THEN
                pg_catalog.has_table_privilege(oid, 'INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, TRIGGER')
                OR pg_catalog.has_any_column_privilege(oid, 'INSERT, UPDATE, REFERENCES')
                OR CASE WHEN pg_catalog.current_setting('server_version_num')::int >= 170000
                        THEN pg_catalog.has_table_privilege(oid, 'MAINTAIN') ELSE false END
              ELSE false END
          )
          AND pg_catalog.current_setting('lo_compat_privileges') = 'off'
          AND NOT EXISTS (
            SELECT FROM pg_catalog.pg_largeobject_metadata lo, pg_catalog.aclexplode(lo.lomacl) acl
            WHERE acl.grantee IN (0, r.oid) AND acl.privilege_type = 'UPDATE'
          )
          AND NOT EXISTS (
            SELECT FROM pg_catalog.pg_proc WHERE prosecdef AND pg_catalog.has_function_privilege(oid, 'EXECUTE')
          )
      SQL

      private

      def configure_connection
        super
        return if verified_read_only?

        raise "Cannot verify shared read-only PostgreSQL connection for #{pool.db_config.name}"
      end

      def verified_read_only?
        @raw_connection.exec_params(CHECK, @config.values_at(:username, :database)) { it.ntuples == 1 }
      rescue PG::Error
        false
      end
    end
  end
end
