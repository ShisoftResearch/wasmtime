package baseline;

import junit.framework.JUnit4TestAdapter;
import junit.framework.Test;

public final class IndexSuite {
    public static Test suite() {
        return new JUnit4TestAdapter(org.deuce.benchmark.stmbench7.test.backend.IndexTest.class);
    }
}
